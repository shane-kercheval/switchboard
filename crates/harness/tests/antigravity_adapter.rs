//! Integration tests for `AntigravityAdapter`: drive the dual-source producer
//! end-to-end with the `fake_agy` fixture binary, which creates the
//! conversation directory under `$HOME` and writes `transcript.jsonl` while the
//! child runs — exercising the orchestration (UUID capture → tail → terminator
//! → post-exit drain → outcome) that was previously only reachable via
//! `make test-live`. These run as part of `make test`; live tests against the
//! real `agy` CLI live in `crates/harness/tests/live.rs`.

use std::path::Path;

use futures::StreamExt;
use serde_json::{Value, json};
use switchboard_core::{AgentRecord, HarnessKind, SessionLocator};
use switchboard_harness::antigravity::paths;
use switchboard_harness::antigravity::{FAKE_AGY_INVOCATIONS_FILE, FAKE_AGY_SCRIPT_FILE};
use switchboard_harness::{
    AdapterEvent, AntigravityAdapter, ContentKind, DispatchError, DispatchOptions, FailureKind,
    HarnessAdapter, SessionInventory, Turn, TurnItem, TurnOutcome, TurnStatus,
    load_antigravity_transcript,
};
use uuid::Uuid;

const FAKE_AGY: &str = env!("CARGO_BIN_EXE_fake_agy");

/// Hang-guard for the auth fast-fail tests. Their fixtures park forever, so a
/// working fast-fail finishes in well under a second and a broken one would
/// hang indefinitely — this bound exists only to turn that hang into a legible
/// failure. Deliberately generous: these run alongside the full workspace
/// suite, where process-spawn contention makes any tight wall-clock bound
/// flaky, and tightening it would not make the assertion any stronger.
const FAST_FAIL_HANG_GUARD: std::time::Duration = std::time::Duration::from_mins(1);
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/antigravity");

fn agy_agent() -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "test-agy".to_owned(),
        harness: HarnessKind::Antigravity,
        session_locator: None,
        created_at: chrono::Utc::now(),
    }
}

/// An agent resuming an existing conversation — its locator is already on the
/// record (as the dispatcher's live-read factory would supply it).
fn agy_agent_resuming(conversation_id: Uuid) -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        session_locator: Some(SessionLocator::Uuid(conversation_id)),
        ..agy_agent()
    }
}

/// The conversation UUID carried by the dispatch's capture event, or `None` if
/// it emitted none (a plain resume). Asserts at most one capture per dispatch —
/// the adapter must emit it once on first capture / fork-and-heal, never twice.
fn captured_uuid(events: &[AdapterEvent]) -> Option<Uuid> {
    let mut captures = events.iter().filter_map(|e| match e {
        AdapterEvent::SessionLocatorCaptured {
            locator: SessionLocator::Uuid(u),
            ..
        } => Some(*u),
        _ => None,
    });
    let first = captures.next();
    assert!(
        captures.next().is_none(),
        "a dispatch must emit at most one SessionLocatorCaptured event"
    );
    first
}

fn user_record(prompt: &str, ts: &str) -> String {
    json!({
        "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
        "status": "DONE", "created_at": ts,
        "content": format!("<USER_REQUEST>\n{prompt}\n</USER_REQUEST>"),
    })
    .to_string()
}

fn tool_call_record(ts: &str) -> String {
    json!({
        "step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE",
        "status": "DONE", "created_at": ts,
        "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"ls\""}}],
    })
    .to_string()
}

fn tool_result_record(ts: &str, content: &str) -> String {
    json!({
        "step_index": 3, "source": "MODEL", "type": "RUN_COMMAND",
        "status": "DONE", "created_at": ts, "content": content,
    })
    .to_string()
}

fn terminal_record(ts: &str, content: &str) -> String {
    json!({
        "step_index": 4, "source": "MODEL", "type": "PLANNER_RESPONSE",
        "status": "DONE", "created_at": ts, "content": content,
    })
    .to_string()
}

fn drip(line: &str, delay_ms: u64) -> Value {
    json!({"json": line, "text": line, "delay_ms": delay_ms})
}

fn write_script(cwd: &Path, script: &Value) {
    std::fs::write(cwd.join(FAKE_AGY_SCRIPT_FILE), script.to_string()).unwrap();
}

fn stage_registries(home: &Path, cwd: &Path) {
    std::fs::create_dir_all(paths::config_root(home)).unwrap();
    std::fs::write(
        paths::mcp_config_path(home),
        r#"{"mcpServers":{"tiddly":{"command":"tiddly-bin"}}}"#,
    )
    .unwrap();
    let skill = paths::plugins_root(home)
        .join("chrome-devtools-plugin")
        .join("skills")
        .join("troubleshooting");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "# troubleshooting").unwrap();
    for (base, name) in [
        (home, "troubleshooting"),
        (cwd, "troubleshooting"),
        (cwd, "workspace-only"),
    ] {
        let standalone = base.join(".agents/skills").join(name);
        std::fs::create_dir_all(&standalone).unwrap();
        std::fs::write(standalone.join("SKILL.md"), "# standalone troubleshooting").unwrap();
    }
}

async fn dispatch(
    adapter: &AntigravityAdapter,
    agent: &AgentRecord,
    cwd: &Path,
    prompt: &str,
) -> Vec<AdapterEvent> {
    let stream = adapter
        .dispatch(
            agent,
            cwd,
            prompt,
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed");
    stream.collect().await
}

fn outcome(events: &[AdapterEvent]) -> &TurnOutcome {
    events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::TurnEnd { outcome, .. } => Some(outcome),
            _ => None,
        })
        .expect("a TurnEnd event")
}

fn count<P: Fn(&AdapterEvent) -> bool>(events: &[AdapterEvent], pred: P) -> usize {
    events.iter().filter(|e| pred(e)).count()
}

/// A first turn that captures the server-assigned UUID, tails the transcript
/// for tool lifecycle and the answer text, and emits the capture event. Timed
/// record appends force some records to be tailed mid-loop and the rest in the
/// post-exit drain — so the single-emission assertions also prove the cursor
/// advances and never re-emits across drains.
#[tokio::test]
async fn first_turn_captures_uuid_tails_tools_and_completes() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "records": [
                {"json": user_record("remember mango", "2026-05-19T19:00:00Z"), "delay_ms": 40},
                {"json": tool_call_record("2026-05-19T19:00:01Z"), "delay_ms": 40},
                {"json": tool_result_record("2026-05-19T19:00:02Z", "Output:\nMARKER.txt\n"), "delay_ms": 40},
                {"json": terminal_record("2026-05-19T19:00:03Z", "mango"), "delay_ms": 40},
            ],
            "stdout": [drip("mango", 40)],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "remember mango").await;

    assert!(matches!(outcome(&events), TurnOutcome::Completed));
    assert_eq!(
        count(&events, |e| matches!(e, AdapterEvent::ToolStarted { .. })),
        1,
        "exactly one ToolStarted (no re-emission across drains)"
    );
    assert_eq!(
        count(&events, |e| matches!(e, AdapterEvent::ToolCompleted { .. })),
        1,
        "exactly one ToolCompleted"
    );
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        text.contains("mango"),
        "answer text emitted from the transcript"
    );

    // Capture event emitted with the server-assigned UUID — the dispatcher
    // persists it to the registry (no sidecar written by the adapter).
    assert_eq!(captured_uuid(&events), Some(uuid));
}

/// `fake_agy` writes everything and exits with zero delays — before any 100ms
/// poll tick can run. The post-exit final capture must still bind and emit
/// the UUID, and the turn must complete.
#[tokio::test]
async fn fast_first_turn_still_captures_uuid() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "records": [
                {"json": user_record("quick", "2026-05-19T19:00:00Z"), "delay_ms": 0},
                {"json": terminal_record("2026-05-19T19:00:01Z", "done"), "delay_ms": 0},
            ],
            "stdout": [drip("done", 0)],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "quick").await;
    assert!(matches!(outcome(&events), TurnOutcome::Completed));
    assert_eq!(
        captured_uuid(&events),
        Some(uuid),
        "post-exit capture still emits the UUID on the fast path"
    );
}

/// A reply streamed but no matching `brain/<uuid>/` directory exists (a broken
/// transcript path). The agent can't be made resumable, so the turn must fail
/// loud rather than silently complete on the stdout answer.
#[tokio::test]
async fn unresumable_when_no_conversation_dir_appears() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            "create_brain_dir": false,
            "stdout": [drip("here is an answer with no conversation dir", 0)],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "orphan").await;
    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::AdapterFailure,
            message,
        } => assert!(message.contains("cannot be resumed"), "got: {message}"),
        other => panic!("expected unresumable AdapterFailure, got {other:?}"),
    }
}

/// Resilience: if `agy`'s CLI log ever stops naming the conversation (the
/// Google-internal log line moves on a version bump), capture must degrade to
/// the brain-dir prompt-correlation fallback rather than fail every turn.
/// `suppress_conversation_log` omits the id lines while still creating the
/// brain dir, so only the fallback can bind the UUID.
#[tokio::test]
async fn capture_falls_back_to_brain_dir_when_log_omits_the_id() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "suppress_conversation_log": true,
            "records": [
                {"json": user_record("fallback please", "2026-05-19T19:00:00Z"), "delay_ms": 0},
                {"json": terminal_record("2026-05-19T19:00:01Z", "ok"), "delay_ms": 0},
            ],
            "stdout": [drip("ok", 0)],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "fallback please").await;
    assert!(
        matches!(outcome(&events), TurnOutcome::Completed),
        "fallback prompt-correlation should still bind the conversation"
    );
    assert_eq!(
        captured_uuid(&events),
        Some(uuid),
        "capture event emitted via the fallback path"
    );
}

/// The load-bearing case. A resume whose `--conversation <stale>` expired
/// server-side: `agy` warns and forks a fresh conversation. The adapter must
/// (a) emit a capture event healing the locator to the new UUID, (b) surface the
/// forked turn's tool events (re-pointed transcript), and (c) make the *next*
/// dispatch (whose record now holds the healed UUID) resume that UUID.
#[tokio::test]
async fn fork_and_heal_recaptures_new_conversation_and_next_dispatch_resumes_it() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let stale_uuid = Uuid::new_v4();
    let new_uuid = Uuid::new_v4();

    // Dispatch 1 resumes the stale UUID (carried on the record); agy can't find
    // it and forks `new_uuid`.
    let agent1 = agy_agent_resuming(stale_uuid);
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": new_uuid.to_string(),
            "warning_not_found": stale_uuid.to_string(),
            "records": [
                {"json": user_record("first prompt", "2026-05-19T19:00:00Z"), "delay_ms": 0},
                {"json": tool_call_record("2026-05-19T19:00:01Z"), "delay_ms": 0},
                {"json": tool_result_record("2026-05-19T19:00:02Z", "ok"), "delay_ms": 0},
                {"json": terminal_record("2026-05-19T19:00:03Z", "answer one"), "delay_ms": 0},
            ],
            "stdout": [drip("answer one", 0)],
            "exit_code": 0,
        }),
    );
    let events1 = dispatch(&adapter, &agent1, cwd.path(), "first prompt").await;

    // (c-prereq) Turn still completes — a real answer streamed.
    assert!(matches!(outcome(&events1), TurnOutcome::Completed));
    // (b) The forked conversation's tools surfaced (re-pointed transcript).
    assert_eq!(
        count(&events1, |e| matches!(e, AdapterEvent::ToolStarted { .. })),
        1,
        "forked turn's tool surfaced"
    );
    assert_eq!(
        count(&events1, |e| matches!(
            e,
            AdapterEvent::ToolCompleted { .. }
        )),
        1
    );
    // (a) Capture event heals the locator to the forked UUID — the dispatcher
    // persists it, so the next turn's record carries `new_uuid`.
    assert_eq!(
        captured_uuid(&events1),
        Some(new_uuid),
        "fork-and-heal emits a capture event with the forked UUID"
    );

    // Dispatch 2: a normal resume against the healed UUID (as the dispatcher's
    // live-read factory would now supply it). It must pass --conversation
    // <new_uuid> and emit no further capture.
    let agent2 = agy_agent_resuming(new_uuid);
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": new_uuid.to_string(),
            "records": [
                {"json": user_record("second prompt", "2026-05-19T19:05:00Z"), "delay_ms": 0},
                {"json": terminal_record("2026-05-19T19:05:01Z", "answer two"), "delay_ms": 0},
            ],
            "stdout": [drip("answer two", 0)],
            "exit_code": 0,
        }),
    );
    let events2 = dispatch(&adapter, &agent2, cwd.path(), "second prompt").await;
    assert!(matches!(outcome(&events2), TurnOutcome::Completed));
    assert_eq!(
        captured_uuid(&events2),
        None,
        "a plain resume (locator unchanged) emits no capture event"
    );

    // (c) The post-heal dispatch resumed the healed UUID.
    let invocations = std::fs::read_to_string(cwd.path().join(FAKE_AGY_INVOCATIONS_FILE)).unwrap();
    let lines: Vec<&str> = invocations.lines().collect();
    assert_eq!(lines.len(), 2, "two dispatches recorded");
    assert!(
        lines[1].contains(&format!("--conversation {new_uuid}")),
        "second dispatch must resume the healed UUID; got: {}",
        lines[1]
    );
}

/// **Live/hydrated parity** over the real capture that motivated M3
/// (`tool-failure-cross-planner.transcript.jsonl`): `view_file` rejected — agy
/// writes no record for it — then `run_command` succeeding.
///
/// Drives **both readers from one run**: `fake_agy` replays the captured
/// records and the matching tool-`ERROR` stream event, the live events are
/// collected from the adapter, and the transcript `fake_agy` actually wrote is
/// then hydrated. An earlier version of this test only called the hydrator and
/// asserted properties of that one side — it could not have detected the very
/// divergence its name claims to guard.
///
/// Parity is **structural, not textual, and deliberately so**: live, the
/// rejected tool carries agy's own per-tool message from the control stream;
/// that message never reaches disk, so the reopened view shows the shared
/// neutral constant. Demanding identical text would assert a falsehood about
/// what disk can recover. Timing is likewise excluded — `ToolCompleted` carries
/// no timestamp, so there is no live value to compare against hydration's
/// `completed_at`; that contract is asserted separately on each side.
#[tokio::test]
async fn live_and_hydrated_views_agree_on_a_rejected_tool() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    // Replay the captured transcript through `fake_agy`, minus the record agy
    // never writes for a rejected call — the stream reports that one instead.
    let captured = std::fs::read_to_string(format!(
        "{FIXTURES}/tool-failure-cross-planner.transcript.jsonl"
    ))
    .unwrap();
    let records: Vec<Value> = captured
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| json!({"json": line, "delay_ms": 0}))
        .collect();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [
                init_event(uuid),
                // view_file is planner step 2, call 0 → its result slot is 3.
                tool_error_event(3),
                result_event("SUCCESS", None),
            ],
            "records": records,
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "two tools").await;

    // Live side: (tool_use_id, is_error, output present).
    let mut live: Vec<(String, bool, bool)> = events
        .iter()
        .filter_map(|event| match event {
            AdapterEvent::ToolCompleted {
                tool_use_id,
                output,
                is_error,
                ..
            } => Some((tool_use_id.clone(), *is_error, !output.trim().is_empty())),
            _ => None,
        })
        .collect();

    // Hydrated side: the transcript `fake_agy` just wrote.
    let loaded =
        load_antigravity_transcript(home.path(), cwd.path(), Some(uuid), agent.id).unwrap();
    let agent_turn = loaded
        .turns
        .iter()
        .find(|t| matches!(t, Turn::Agent { .. }))
        .expect("an agent turn");
    let Turn::Agent { items, .. } = agent_turn else {
        unreachable!()
    };
    let mut hydrated: Vec<(String, bool, bool)> = items
        .iter()
        .filter_map(|item| match item {
            TurnItem::Tool {
                tool_use_id,
                output,
                is_error,
                ..
            } => Some((
                tool_use_id.clone(),
                is_error.unwrap_or(false),
                output.as_deref().is_some_and(|o| !o.trim().is_empty()),
            )),
            _ => None,
        })
        .collect();

    live.sort();
    hydrated.sort();
    assert_eq!(
        live.len(),
        2,
        "both calls must resolve live; got: {events:?}"
    );
    assert_eq!(
        live, hydrated,
        "the live and reopened views must agree on which tool failed and that \
         both resolved"
    );
    // Pin the expectation itself, so a change that corrupts *both* readers in
    // the same direction still fails rather than agreeing on the wrong answer.
    assert_eq!(
        live,
        vec![
            ("2:0:view_file".to_owned(), true, true),
            ("4:0:run_command".to_owned(), false, true),
        ]
    );
}

/// The agy 1.4.2 twin of the test above. A rejected call is now reported on
/// both channels: the stream's `state:"ERROR"` step and a `status:"ERROR"`
/// transcript result. A command that exits non-zero is reported only by its
/// transcript header. What the user sees must be one failed row per tool,
/// carrying the transcript's message, live and after reopening alike.
///
/// The stream's message is deliberately different from the transcript's, so
/// the assertion proves which channel settled the row.
#[tokio::test]
async fn live_and_hydrated_views_agree_on_failures_agy_reports_on_both_channels() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    let transcript_error = "declaring permissions: cortex tool replace_file_content: convert tool call for permissions: model output error: invalid tool call error (invalid_args) /tmp/agyprobe/ABSENT_EDIT.txt does not exist in the current location.";
    let records = [
        json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-10-19T17:59:38Z","content":"<USER_REQUEST>\nedit then list\n</USER_REQUEST>"}),
        json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-19T17:59:39Z","tool_calls":[{"name":"replace_file_content","args":{"TargetContent":"\"alpha\"","ReplacementContent":"\"beta\"","TargetFile":"\"/tmp/agyprobe/ABSENT_EDIT.txt\""}}]}),
        json!({"step_index":2,"source":"MODEL","type":"GENERIC","status":"ERROR","created_at":"2026-10-19T17:59:42Z","error":transcript_error,"content":format!("Created At: 2026-10-19T12:59:42-05:00\nCompleted At: 2026-10-19T12:59:42-05:00\nEncountered error in step execution: {transcript_error}")}),
        json!({"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-19T17:59:42Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"ls /definitely/not/here\"","Cwd":"\"/tmp/agyprobe/cwd\""}}]}),
        json!({"step_index":4,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-10-19T17:59:44Z","content":"Created At: 2026-10-19T12:59:44-05:00\nCompleted At: 2026-10-19T12:59:44-05:00\n\nThe command exited with code 1.\nOutput:\nls: /definitely/not/here: No such file or directory\r\n\n"}),
        json!({"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-19T17:59:44Z","content":"done"}),
    ]
    .iter()
    .map(|record| json!({"json": record.to_string(), "delay_ms": 0}))
    .collect::<Vec<Value>>();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [
                init_event(uuid),
                drip(
                    &json!({
                        "event": "step_update",
                        "step_update": {
                            "step_index": 2, "state": "ERROR", "step_type": "tool",
                            "tool_name": "replace_file_content",
                            "tool_info": {"error": {"type": "TOOL_ERROR", "message": "the stream's copy of the failure"}},
                        },
                    })
                    .to_string(),
                    0,
                ),
                result_event("SUCCESS", None),
            ],
            "records": records,
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "edit then list").await;
    let live: Vec<(String, bool, String)> = events
        .iter()
        .filter_map(|event| match event {
            AdapterEvent::ToolCompleted {
                tool_use_id,
                output,
                is_error,
                ..
            } => Some((tool_use_id.clone(), *is_error, output.clone())),
            _ => None,
        })
        .collect();

    let loaded =
        load_antigravity_transcript(home.path(), cwd.path(), Some(uuid), agent.id).unwrap();
    let Some(Turn::Agent { items, .. }) = loaded
        .turns
        .iter()
        .find(|t| matches!(t, Turn::Agent { .. }))
    else {
        panic!("an agent turn; got: {loaded:?}")
    };
    let hydrated: Vec<(String, bool, String)> = items
        .iter()
        .filter_map(|item| match item {
            TurnItem::Tool {
                tool_use_id,
                output,
                is_error,
                ..
            } => Some((
                tool_use_id.clone(),
                is_error.unwrap_or(false),
                output.clone().unwrap_or_default(),
            )),
            _ => None,
        })
        .collect();

    assert_eq!(
        live.iter()
            .map(|(id, is_error, _)| (id.as_str(), *is_error))
            .collect::<Vec<_>>(),
        vec![
            ("1:0:replace_file_content", true),
            ("3:0:run_command", true)
        ],
        "exactly one failed completion per tool; got: {events:?}"
    );
    assert_eq!(
        live[0].2, transcript_error,
        "the transcript's message, not the stream's"
    );
    assert!(live[1].2.contains("No such file or directory"), "{live:?}");
    assert_eq!(
        live, hydrated,
        "reopening must show what the live view showed"
    );
}

/// The timing half of the live/hydrated contract, asserted separately on each
/// side because the two carry it differently: `AdapterEvent::ToolCompleted` has
/// no timestamp field, so there is nothing to compare against hydration's
/// `completed_at`.
///
/// **Hydration:** an orphaned tool closes at the *turn's* end, not its own
/// start. Stamping its start would report a zero-duration tool that finished
/// before tools which actually ran after it — in this capture, `view_file`
/// starts 11s before the turn ends and 5s before `run_command` even begins.
#[tokio::test]
async fn hydrated_orphan_tool_closes_at_turn_end_not_at_its_start() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    let dest = paths::transcript_path(home.path(), uuid);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::copy(
        format!("{FIXTURES}/tool-failure-cross-planner.transcript.jsonl"),
        &dest,
    )
    .unwrap();

    let loaded =
        load_antigravity_transcript(home.path(), cwd.path(), Some(uuid), agent.id).unwrap();
    let agent_turn = loaded
        .turns
        .iter()
        .find(|t| matches!(t, Turn::Agent { .. }))
        .expect("an agent turn");
    let Turn::Agent {
        items,
        ended_at: turn_ended_at,
        ..
    } = agent_turn
    else {
        unreachable!()
    };

    let orphan = items
        .iter()
        .find_map(|item| match item {
            TurnItem::Tool {
                tool_use_id,
                started_at,
                completed_at,
                is_error: Some(true),
                ..
            } if tool_use_id.starts_with("2:0:") => Some((*started_at, *completed_at)),
            _ => None,
        })
        .expect("the rejected view_file call");
    let (started_at, completed_at) = orphan;

    assert_eq!(
        completed_at, *turn_ended_at,
        "the orphaned tool must close when the turn closed"
    );
    assert!(
        completed_at.is_some_and(|done| done > started_at),
        "must not report a zero-duration tool: started {started_at:?}, completed {completed_at:?}"
    );

    // And it must not appear to have finished before a tool that ran later.
    let later_start = items
        .iter()
        .find_map(|item| match item {
            TurnItem::Tool {
                tool_use_id,
                started_at,
                ..
            } if tool_use_id.starts_with("4:0:") => Some(*started_at),
            _ => None,
        })
        .expect("the run_command call");
    assert!(
        completed_at.is_some_and(|done| done >= later_start),
        "the failed tool must not sort as finishing before a tool that started after it"
    );
}

/// **Live:** the synthetic close-out for a rejected tool is emitted after the
/// transcript's own content and before `TurnEnd` — the ordering that "closes at
/// turn end" actually means on the live side.
#[tokio::test]
async fn live_orphan_tool_closes_after_content_and_before_turn_end() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [init_event(uuid), tool_error_event(3), result_event("SUCCESS", None)],
            "records": [
                {"json": user_record("hi", "2026-05-19T19:00:00Z"), "delay_ms": 0},
                {"json": tool_call_record("2026-05-19T19:00:01Z"), "delay_ms": 0},
                {"json": terminal_record("2026-05-19T19:00:02Z", "ack"), "delay_ms": 20},
            ],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    let position = |pred: fn(&AdapterEvent) -> bool| {
        events
            .iter()
            .position(pred)
            .unwrap_or_else(|| panic!("event not found in: {events:?}"))
    };

    let answer = position(|e| {
        matches!(
            e,
            AdapterEvent::ContentChunk {
                kind: switchboard_harness::ContentKind::Text,
                ..
            }
        )
    });
    let closed = position(|e| matches!(e, AdapterEvent::ToolCompleted { is_error: true, .. }));
    let turn_end = position(|e| matches!(e, AdapterEvent::TurnEnd { .. }));

    assert!(
        answer < closed,
        "the close-out runs after the transcript's content is drained"
    );
    assert!(
        closed < turn_end,
        "the close-out must precede TurnEnd so the tool is resolved on the turn"
    );
}

/// Hydration against a real-shape `transcript.jsonl` captured from `agy`
/// (multi-step tool use). Stages it where the loader resolves the path from the
/// conversation UUID and asserts the reconstructed turns.
#[tokio::test]
async fn hydration_reconstructs_real_tool_use_transcript() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    let dest = paths::transcript_path(home.path(), uuid);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::copy(format!("{FIXTURES}/tool-use.transcript.jsonl"), &dest).unwrap();

    let loaded =
        load_antigravity_transcript(home.path(), cwd.path(), Some(uuid), agent.id).unwrap();

    assert_eq!(loaded.turns.len(), 2, "one user + one agent turn");
    assert!(loaded.warnings.is_empty());
    match &loaded.turns[0] {
        Turn::User { text, .. } => assert!(text.contains("Read the file MARKER.txt")),
        other => panic!("expected user turn, got {other:?}"),
    }
    match &loaded.turns[1] {
        Turn::Agent { status, items, .. } => {
            assert_eq!(*status, TurnStatus::Complete);
            let tools = items
                .iter()
                .filter(|i| matches!(i, TurnItem::Tool { .. }))
                .count();
            assert_eq!(tools, 2, "run_command + view_file, both completed");
            // Both tools paired to their result records (FIFO).
            for item in items {
                if let TurnItem::Tool {
                    output,
                    completed_at,
                    ..
                } = item
                {
                    assert!(output.is_some());
                    assert!(completed_at.is_some());
                }
            }
            // Terminal answer text emitted (hydration, unlike live, has no
            // stdout to replay).
            assert!(items.iter().any(|i| matches!(
                i,
                TurnItem::Text { text, .. } if text.contains("SWITCHBOARD_AGY_PROBE_42")
            )));
        }
        other => panic!("expected agent turn, got {other:?}"),
    }
    assert_eq!(loaded.meta.unwrap().model, "Gemini 3.5 Flash");
}

/// Regression: on a resume turn `agy` replays the whole conversation's prior
/// answers to stdout. The turn's bubble must contain only the **new** answer
/// (sourced from the transcript's per-turn record), not the replayed history.
#[tokio::test]
async fn resume_turn_does_not_accumulate_prior_answers() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();

    // Turn 1 (fresh): answer "ALPHA". Captures `uuid`.
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "records": [
                {"json": user_record("first", "2026-05-19T19:00:00Z"), "delay_ms": 0},
                {"json": terminal_record("2026-05-19T19:00:01Z", "ALPHA"), "delay_ms": 0},
            ],
            "stdout": [drip("ALPHA", 0)],
            "exit_code": 0,
        }),
    );
    let events1 = dispatch(&adapter, &agy_agent(), cwd.path(), "first").await;
    assert_eq!(captured_uuid(&events1), Some(uuid));

    // Turn 2 (resume): the dispatcher would have persisted `uuid` onto the
    // record, so the resuming agent carries it. The new answer is "BETA", but
    // stdout replays "ALPHA" then "BETA" — the producer must emit only "BETA"
    // (from the transcript, past the resume cursor).
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "records": [
                {"json": user_record("second", "2026-05-19T19:05:00Z"), "delay_ms": 0},
                {"json": terminal_record("2026-05-19T19:05:01Z", "BETA"), "delay_ms": 0},
            ],
            "stdout": [drip("ALPHA", 0), drip("BETA", 0)],
            "exit_code": 0,
        }),
    );
    let events = dispatch(&adapter, &agy_agent_resuming(uuid), cwd.path(), "second").await;

    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        text.contains("BETA"),
        "new answer must appear; got {text:?}"
    );
    assert!(
        !text.contains("ALPHA"),
        "prior turn's answer must NOT accumulate into this turn; got {text:?}"
    );
}

/// Output appeared but the transcript holds no terminal answer (a `tool_call`
/// + result but no closing `PLANNER_RESPONSE`, e.g. a transcript-path break or
/// truncation). Since stdout is no longer rendered, the turn must fail loud
/// rather than complete with a blank bubble.
#[tokio::test]
async fn output_without_transcript_terminal_answer_fails_loud() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "records": [
                {"json": user_record("do work", "2026-05-19T19:00:00Z"), "delay_ms": 0},
                {"json": tool_call_record("2026-05-19T19:00:01Z"), "delay_ms": 0},
                {"json": tool_result_record("2026-05-19T19:00:02Z", "ran"), "delay_ms": 0},
                // No terminal PLANNER_RESPONSE answer record.
            ],
            "stdout": [drip("some stdout output", 0)],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "do work").await;
    // The tool still surfaced...
    assert_eq!(
        count(&events, |e| matches!(e, AdapterEvent::ToolCompleted { .. })),
        1
    );
    // ...but with no readable answer the turn fails loud, not blank-Completed.
    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::AdapterFailure,
            message,
        } => assert!(
            message.contains("could not read the answer"),
            "got: {message}"
        ),
        other => panic!("expected AdapterFailure, got {other:?}"),
    }
}

/// `agy` falls back to interactive OAuth when the keyring token is stale,
/// printing `Authentication required…` to stdout and blocking ~30s. The
/// producer fast-fails on that stdout line and emits `AuthFailure`. Driven by
/// `fake_agy` (stdout drip) rather than a stderr fixture — it exercises the
/// real stdout detection path non-destructively (no Keychain mutation).
#[tokio::test]
async fn auth_failure_line_on_stdout_emits_auth_failure() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            "create_brain_dir": false,
            // `hang` (park after dripping, never self-exit) models real `agy`
            // blocking ~30s on interactive OAuth, so the adapter's stdout
            // auth-detection deterministically force-kills it. A clean self-exit
            // (`exit_code: 0`) instead manufactures a race: on a loaded CI box the
            // process-exit can beat detection, yielding AdapterFailure ("no
            // answer") rather than AuthFailure. The detection path under test is
            // unchanged — this just stops the fake from exiting out from under it.
            "stdout": [drip("Authentication required. Please visit the URL to log in:", 0)],
            "hang": true,
        }),
    );

    // Same hang-guard as the stderr siblings below: the fixture parks forever,
    // so a broken fast-fail would stall the whole default suite rather than
    // report a bounded failure.
    let events = tokio::time::timeout(
        FAST_FAIL_HANG_GUARD,
        dispatch(&adapter, &agent, cwd.path(), "hi"),
    )
    .await
    .expect("stdout auth line must force-kill agy, not wait out the OAuth window");
    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::AuthFailure,
            ..
        } => {}
        other => panic!("expected AuthFailure, got {other:?}"),
    }
}

/// `agy` 1.1.x moved its `Error:` diagnostics from stdout to stderr (probed
/// @ 1.1.19: a print-timeout is `Error: timeout waiting for response` on
/// stderr with exit 1, where it used to be on stdout with exit 0). The whole
/// classification path — not just the pure classifier — must surface it
/// verbatim as a `HarnessError`; before the stderr scan it degraded to the
/// generic "exited without producing an answer" `AdapterFailure`.
#[tokio::test]
async fn error_line_on_stderr_surfaces_as_harness_error() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            // A timeout kills the turn before any conversation dir exists.
            "create_brain_dir": false,
            "stderr": [drip("Error: timeout waiting for response", 0)],
            "exit_code": 1,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message,
        } => assert_eq!(message, "Error: timeout waiting for response"),
        other => panic!("expected HarnessError, got {other:?}"),
    }
}

/// The auth fast-fail must fire from **stderr**, not just stdout.
///
/// Whether `agy` 1.1.19 still prints `Authentication required…` on stdout is
/// **unverified** — reproducing it requires logging the developer out, and the
/// probe that attempted it disrupted a live session. The adapter therefore
/// watches both streams, and this test covers the stderr half.
///
/// It is deliberately end-to-end rather than a `classify_outcome` unit test.
/// stderr is drained by a separate task that is only awaited *after* the child
/// exits, so a post-exit classification test would pass even if the mid-run
/// force-kill never fired — leaving a real logged-out turn hung for the ~30s
/// OAuth window.
///
/// **What proves the contract is the fixture, not the clock.** `fake_agy`
/// parks forever and never closes stdout, so the producer loop can never reach
/// its `stdout_eof && exit_status` terminator on its own: the dispatch
/// completing *at all* means the adapter detected the auth line and killed the
/// child. The `timeout` only converts a regression from an infinite hang into
/// a legible failure, so it is set generously rather than tightly — a tight
/// bound would add load-sensitivity (this runs alongside the whole workspace
/// suite) without strengthening the proof by one bit.
#[tokio::test]
async fn auth_failure_line_on_stderr_fast_fails_and_reaps_the_child() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            "create_brain_dir": false,
            "stderr": [drip("Authentication required. Please visit the URL to log in:", 0)],
            "hang": true,
        }),
    );

    let events = tokio::time::timeout(
        FAST_FAIL_HANG_GUARD,
        dispatch(&adapter, &agent, cwd.path(), "hi"),
    )
    .await
    .expect("stderr auth line must force-kill agy, not wait out the OAuth window");

    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::AuthFailure,
            message,
        } => assert!(
            message.contains("Antigravity authentication required"),
            "authored auth message expected; got: {message}"
        ),
        other => panic!("expected AuthFailure, got {other:?}"),
    }
}

/// End-to-end version of the eviction guard: the stderr tail holds 16 lines
/// and front-evicts, so a signal read back from it is gone once a chatty burst
/// follows. Here the auth line is buried under 20 benign lines *and* the
/// process then parks — so the turn can only finish if the fast-fail fired
/// from state captured while stderr was being drained, not from a later scan
/// of the tail. As above, the parked fixture is what proves the contract; the
/// timeout is a hang-guard, not a latency assertion.
#[tokio::test]
async fn auth_line_buried_under_stderr_chatter_still_fast_fails() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();

    let mut stderr = vec![drip(
        "Authentication required. Please visit the URL to log in:",
        0,
    )];
    stderr.extend((0..20).map(|i| drip(&format!("benign follow-up line {i}"), 0)));

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            "create_brain_dir": false,
            "stderr": stderr,
            "hang": true,
        }),
    );

    let events = tokio::time::timeout(
        FAST_FAIL_HANG_GUARD,
        dispatch(&adapter, &agent, cwd.path(), "hi"),
    )
    .await
    .expect("auth signal must survive stderr-tail eviction and force-kill agy");

    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::AuthFailure,
            ..
        } => {}
        other => panic!("expected AuthFailure, got {other:?}"),
    }
}

/// Same eviction hazard for the `Error:` signal: the real failure message must
/// survive a burst of trailing stderr rather than degrading to the generic
/// "exited without producing an answer" `AdapterFailure`.
#[tokio::test]
async fn error_line_buried_under_stderr_chatter_still_surfaces_verbatim() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();

    let mut stderr = vec![drip("Error: timeout waiting for response", 0)];
    stderr.extend((0..20).map(|i| drip(&format!("benign follow-up line {i}"), 0)));

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            "create_brain_dir": false,
            "stderr": stderr,
            "exit_code": 1,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message,
        } => assert_eq!(message, "Error: timeout waiting for response"),
        other => panic!("expected HarnessError, got {other:?}"),
    }
}

fn init_event(uuid: Uuid) -> Value {
    drip(
        &json!({
            "event": "init",
            "conversation_id": uuid.to_string(),
            "init": {"cwd": "/tmp", "permission_mode": "bypass", "tools": []},
        })
        .to_string(),
        0,
    )
}

fn tool_error_event(step_index: i64) -> Value {
    drip(
        &json!({
            "event": "step_update",
            "step_update": {
                "step_index": step_index, "state": "ERROR",
                "step_type": "tool", "tool_name": "view_file",
            },
        })
        .to_string(),
        0,
    )
}

fn result_event(status: &str, error: Option<&str>) -> Value {
    let mut result = json!({"status": status, "response": ""});
    if let Some(error) = error {
        result["error"] = json!(error);
    }
    drip(&json!({"event": "result", "result": result}).to_string(), 0)
}

async fn assert_stream_content_completes(update: Value, answer: &str) {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    let line = json!({"event": "step_update", "step_update": update}).to_string();
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [init_event(uuid), drip(&line, 0), result_event("SUCCESS", None)],
            "records": [
                {"json": terminal_record("2026-12-05T19:00:01Z", answer), "delay_ms": 0},
            ],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agy_agent(), cwd.path(), "hi").await;
    assert!(
        matches!(outcome(&events), TurnOutcome::Completed),
        "expected Completed, got {:?}",
        outcome(&events)
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AdapterEvent::ContentChunk { text, .. } if text == answer
    )));
}

#[tokio::test]
async fn auth_words_in_successful_tool_output_do_not_fail_the_turn() {
    assert_stream_content_completes(
        json!({
            "step_index": 3, "state": "DONE", "step_type": "tool", "tool_name": "view_file",
            "tool_info": {"output": "Error: authentication timed out."},
        }),
        "ack",
    )
    .await;
}

#[tokio::test]
async fn auth_words_in_answer_delta_do_not_fail_the_turn() {
    let answer = "not logged into Antigravity";
    assert_stream_content_completes(
        json!({
            "step_index": 3, "state": "ACTIVE", "step_type": "agent_response",
            "text_delta": answer,
        }),
        answer,
    )
    .await;
}

#[tokio::test]
async fn failed_result_with_auth_error_emits_auth_failure() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            "create_brain_dir": false,
            "stream": [result_event("ERROR", Some("authentication failed or timed out"))],
            "exit_code": 1,
        }),
    );

    let events = dispatch(&adapter, &agy_agent(), cwd.path(), "hi").await;
    assert!(
        matches!(
            outcome(&events),
            TurnOutcome::Failed {
                kind: FailureKind::AuthFailure,
                ..
            }
        ),
        "expected AuthFailure, got {:?}",
        outcome(&events)
    );
}

/// The stream's `init` event is the primary conversation-id capture.
///
/// Both other capture paths are disabled so the stream is the *only* possible
/// source: the CLI-log line is suppressed, and the transcript deliberately
/// omits a `USER_INPUT` record matching the dispatch prompt, which is what the
/// filesystem fallback correlates on. Without that second exclusion the test
/// would pass with the `init` handler deleted — asserting a conclusion its own
/// setup did not support.
#[tokio::test]
async fn stream_init_captures_the_conversation_without_the_log_line() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "suppress_conversation_log": true,
            "stream": [init_event(uuid), result_event("SUCCESS", None)],
            // No prompt-matching USER_INPUT record — see the doc comment.
            "records": [
                {"json": terminal_record("2026-05-19T19:00:01Z", "ack"), "delay_ms": 0},
            ],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    assert_eq!(captured_uuid(&events), Some(uuid));
    assert!(matches!(outcome(&events), TurnOutcome::Completed));
}

/// A stale resume: `agy` reports the conversation gone, forks a fresh one, and
/// the stream's `init` names the replacement. The adapter should heal from that
/// directly rather than falling back to scraping the CLI log or matching prompt
/// text against directories.
///
/// Same discipline as the capture test above — the log line is suppressed and
/// the transcript carries no prompt-matching `USER_INPUT`, so neither fallback
/// can produce the id. The text fork signal is injected so the intended
/// post-loop branch is the one under test.
///
/// Whether a real forked resume's `init` reports the *new* id is unprobed
/// (forcing one needs a server-expired conversation); this pins the adapter's
/// behavior for the shape where it does, and the fallbacks remain covered by
/// `fork_and_heal_recaptures_new_conversation_and_next_dispatch_resumes_it`.
#[tokio::test]
async fn stream_init_heals_a_forked_resume_without_the_log_line() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let stale = Uuid::new_v4();
    let forked = Uuid::new_v4();
    let agent = agy_agent_resuming(stale);

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": forked.to_string(),
            "suppress_conversation_log": true,
            "warning_not_found": stale.to_string(),
            "stream": [init_event(forked), result_event("SUCCESS", None)],
            "records": [
                {"json": terminal_record("2026-05-19T19:00:01Z", "ack"), "delay_ms": 0},
            ],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    assert_eq!(
        captured_uuid(&events),
        Some(forked),
        "the healed locator must be the id the stream reported, not the stale one"
    );
    assert!(
        matches!(outcome(&events), TurnOutcome::Completed),
        "a healed fork still completes; got: {:?}",
        outcome(&events)
    );
}

/// `agy` 1.5.20 and later refuse a `--conversation` they no longer have
/// (probed @ 1.5.24): the stream's `result` fails with `conversation "<id>"
/// not found`, the same line goes to stderr, `agy` exits 1, and no
/// conversation is made. The turn fails with a message saying how to go on,
/// and the agent's conversation id is left alone.
///
/// The fake also leaves another conversation in the brain dir whose
/// `USER_INPUT` echoes this prompt and whose id is in no log, as a fan-out's
/// first turn on another agent would. The stderr line matches the pre-1.5.20
/// fork warning, so treating the refusal as a fork would bind that
/// conversation through the brain-dir fallback.
#[tokio::test]
async fn a_refused_resume_fails_with_guidance_and_keeps_the_conversation_id() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let gone = Uuid::new_v4();
    let other = Uuid::new_v4();
    let agent = agy_agent_resuming(gone);
    let refusal = format!("conversation \"{gone}\" not found");

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": other.to_string(),
            "suppress_conversation_log": true,
            "records": [
                {"json": user_record("hi", "2026-12-04T16:14:08Z"), "delay_ms": 0},
            ],
            "stream": [result_event("ERROR", Some(&refusal))],
            "stderr": [drip(&format!("error: {refusal}"), 0)],
            "exit_code": 1,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    assert_eq!(
        captured_uuid(&events),
        None,
        "a refusal makes no conversation to capture"
    );
    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message,
        } => assert_eq!(
            message,
            &format!(
                "Antigravity no longer has this agent's conversation ({refusal}), so the agent \
                 cannot continue it. It may have been deleted, for example with `agy \
                 conversations clean`. Add a new Antigravity agent to start a new conversation."
            )
        ),
        other => panic!("expected HarnessError, got {other:?}"),
    }
}

/// The reason the stream is load-bearing rather than a nicety: agy 1.1.19
/// writes **no transcript record** for a tool call it rejects, so the tool
/// would otherwise stay pending forever and a later tool's result would
/// FIFO-pair onto it. The stream's `ERROR` step is the only evidence.
#[tokio::test]
async fn stream_tool_error_completes_the_tool_as_failed() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [
                init_event(uuid),
                // Step 3 is the tool result slot the transcript omits.
                tool_error_event(3),
                result_event("SUCCESS", None),
            ],
            "records": [
                {"json": user_record("read a missing file", "2026-05-19T19:00:00Z"), "delay_ms": 0},
                {"json": tool_call_record("2026-05-19T19:00:01Z"), "delay_ms": 0},
                // Note: no tool-result record — that is the upstream data loss.
                {"json": terminal_record("2026-05-19T19:00:02Z", "ack"), "delay_ms": 30},
            ],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "read a missing file").await;
    let completed: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ToolCompleted {
                is_error, output, ..
            } => Some((*is_error, output.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(completed.len(), 1, "got: {events:?}");
    assert!(completed[0].0, "tool must be marked failed");
    assert!(
        !completed[0].1.trim().is_empty(),
        "a failed tool needs a user-facing explanation, not an empty output"
    );
}

/// A failed `result` is the most direct statement of why a turn ended, so its
/// message is surfaced verbatim.
#[tokio::test]
async fn stream_result_error_surfaces_as_harness_error() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [
                init_event(uuid),
                result_event("ERROR", Some("timeout waiting for response")),
            ],
            "records": [
                {"json": user_record("hi", "2026-05-19T19:00:00Z"), "delay_ms": 0},
            ],
            "exit_code": 1,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message,
        } => assert_eq!(message, "timeout waiting for response"),
        other => panic!("expected HarnessError, got {other:?}"),
    }
}

/// The corroboration rule, end to end: agy 1.1.18 shipped a fix for a dropped
/// stream reporting a failed turn as a clean success, so a `SUCCESS` result
/// with nothing readable in the transcript must still fail loud rather than
/// render a blank successful turn.
#[tokio::test]
async fn stream_success_without_a_transcript_answer_still_fails_loud() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [init_event(uuid), result_event("SUCCESS", None)],
            // A user record but no terminal answer.
            "records": [
                {"json": user_record("hi", "2026-05-19T19:00:00Z"), "delay_ms": 0},
            ],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::AdapterFailure,
            ..
        } => {}
        other => panic!("expected fail-loud AdapterFailure, got {other:?}"),
    }
}

/// Non-stream stdout lines must still reach the plain-text handlers — that
/// fallthrough is what keeps the pre-stream control signals working, and
/// whether `agy` still emits them alongside the stream is unverified.
#[tokio::test]
async fn non_stream_stdout_lines_still_reach_the_text_handlers() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [init_event(uuid)],
            // No `result` event; the failure is announced the pre-stream way.
            "stdout": [
                drip("some unstructured chatter", 0),
                drip("Error: timeout waiting for response", 0),
            ],
            "records": [
                {"json": user_record("hi", "2026-05-19T19:00:00Z"), "delay_ms": 0},
            ],
            "exit_code": 1,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message,
        } => assert_eq!(message, "Error: timeout waiting for response"),
        other => panic!("expected the text-path HarnessError, got {other:?}"),
    }
}

/// Wiring seam (dispatch): the loaders run at dispatch time and their output
/// must reach the emitted `SessionMeta`. Proves `ProducerCtx` → `SessionMeta`
/// carries the loaded vecs, which the structural-only live test cannot.
#[tokio::test]
async fn dispatch_session_meta_carries_loaded_registries() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    stage_registries(home.path(), cwd.path());
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "records": [
                {"json": user_record("hi", "2026-05-19T19:00:00Z"), "delay_ms": 0},
                {"json": terminal_record("2026-05-19T19:00:01Z", "ack"), "delay_ms": 0},
            ],
            "stdout": [drip("ack", 0)],
            "exit_code": 0,
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    let meta = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::SessionMeta { .. }))
        .expect("SessionMeta emitted post-terminal");
    match meta {
        AdapterEvent::SessionMeta { inventory, .. } => assert_registries_loaded(inventory),
        other => panic!("expected SessionMeta, got {other:?}"),
    }
}

#[tokio::test]
async fn reply_model_metadata_wins_per_turn_live_and_on_reopen() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let mut agent = agy_agent();
    let uuid = Uuid::new_v4();
    let mut live = Vec::new();
    let mut live_first_payload = (false, false);
    let records: Vec<_> = include_str!("fixtures/antigravity/reply-model.transcript.jsonl")
        .lines()
        .map(|line| {
            (
                line,
                serde_json::from_str::<Value>(line).unwrap()["type"] == "USER_INPUT",
            )
        })
        .collect();
    let turns = records.chunk_by(|_, (_, starts_turn)| !starts_turn);
    for (turn, prompt) in turns.zip([
        "one", "two", "three", "four", "five", "six", "seven", "eight",
    ]) {
        let records: Vec<_> = turn.iter().map(|(line, _)| drip(line, 0)).collect();
        write_script(
            cwd.path(),
            &json!({
                "conversation_uuid": uuid.to_string(),
                "records": records,
                "stream": [init_event(uuid), result_event("success", None)],
            }),
        );
        let events = dispatch(&adapter, &agent, cwd.path(), prompt).await;
        agent.session_locator = Some(SessionLocator::Uuid(uuid));
        let (model, effort) = events
            .iter()
            .find_map(|event| match event {
                AdapterEvent::TurnEnd { model, effort, .. } => Some((model, effort)),
                _ => None,
            })
            .expect("TurnEnd");
        let meta = events
            .iter()
            .find_map(|event| match event {
                AdapterEvent::SessionMeta { model, .. } => Some(model),
                _ => None,
            })
            .expect("SessionMeta");
        assert_eq!(Some(meta.as_str()), model.as_deref(), "{prompt} live meta");
        live.push((model.clone(), effort.clone()));
        assert!(events.iter().any(|event| matches!(
            event, AdapterEvent::ContentChunk { kind: ContentKind::Text, text, .. } if text == "ack"
        )), "{prompt} retained answer");
        if prompt == "one" {
            live_first_payload = (
                events.iter().any(|event| matches!(
                    event, AdapterEvent::ContentChunk { kind: ContentKind::Thinking, text, .. } if text == "checking"
                )),
                events.iter().any(|event| matches!(
                    event, AdapterEvent::ToolStarted { name, .. } if name == "run_command"
                )),
            );
        }
        assert_eq!(outcome(&events), &TurnOutcome::Completed);
    }

    let loaded =
        load_antigravity_transcript(home.path(), cwd.path(), Some(uuid), agent.id).unwrap();
    let reopened: Vec<_> = loaded
        .turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::Agent { model, effort, .. } => Some((model.as_deref(), effort.as_deref())),
            _ => None,
        })
        .collect();
    let expected = [
        (Some("Gemini 4 Neon"), Some("high")),
        (Some("Orchestrator (Neon)"), None),
        (Some("Gemini 4 Carbon"), Some("low")),
        (Some("Orchestrator (Neon)"), None),
        (Some("gemini-future-high-preview"), None),
        (Some("Gemini 4 Argon"), Some("xhigh")),
        (Some("Orchestrator (Neon)"), None),
        (Some("Gemini 4 Carbon"), Some("xhigh")),
    ];
    let live: Vec<_> = live
        .iter()
        .map(|(model, effort)| (model.as_deref(), effort.as_deref()))
        .collect();
    assert_eq!(
        (live.as_slice(), reopened.as_slice()),
        (expected.as_slice(), expected.as_slice())
    );
    assert_eq!(loaded.meta.unwrap().model, "Gemini 4 Carbon");
    assert_reopened_reply_payload(&loaded.turns, live_first_payload);
}

fn assert_reopened_reply_payload(turns: &[Turn], live_first_payload: (bool, bool)) {
    let Turn::Agent { items, .. } = &turns[1] else {
        panic!("expected first agent turn");
    };
    let reopened_first_payload = (
        items.iter().any(|item| {
            matches!(
                item, TurnItem::Text { kind: ContentKind::Thinking, text } if text == "checking"
            )
        }),
        items.iter().any(|item| {
            matches!(
                item, TurnItem::Tool { name, is_error: Some(false), .. } if name == "run_command"
            )
        }),
    );
    assert!(items.iter().any(|item| matches!(
        item, TurnItem::Text { kind: ContentKind::Text, text } if text == "ack"
    )));
    assert_eq!(
        (live_first_payload, reopened_first_payload),
        ((true, true), (true, true)),
        "live and reopened (thinking, tool) from the record with duplicate model keys"
    );
    let Turn::Agent { items, .. } = &turns[5] else {
        panic!("expected third agent turn");
    };
    assert!(items.iter().any(|item| matches!(
        item, TurnItem::Text { kind: ContentKind::Text, text } if text == "ack"
    )));
}

/// Wiring seam (hydration): the same loaders feed `merge_meta_with_loaders`, so
/// hydrated meta must carry non-empty registries alongside the parsed turns.
#[tokio::test]
async fn hydration_meta_carries_loaded_registries() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    stage_registries(home.path(), cwd.path());
    let dest = paths::transcript_path(home.path(), uuid);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(
        &dest,
        format!(
            "{}\n{}\n",
            user_record("hi", "2026-05-19T19:00:00Z"),
            terminal_record("2026-05-19T19:00:01Z", "ack"),
        ),
    )
    .unwrap();

    let loaded =
        load_antigravity_transcript(home.path(), cwd.path(), Some(uuid), agent.id).unwrap();
    let meta = loaded.meta.expect("meta present");
    assert_registries_loaded(&meta.inventory);
    // Registries layer onto the parsed turns, not replace them.
    assert_eq!(loaded.turns.len(), 2);
}

/// Wiring seam (never-dispatched): `None` conversation id still surfaces the
/// registries (the no-sidecar path that `commands.rs` routes through).
#[tokio::test]
async fn hydration_none_conversation_still_surfaces_registries() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let agent = agy_agent();

    stage_registries(home.path(), cwd.path());
    let loaded = load_antigravity_transcript(home.path(), cwd.path(), None, agent.id).unwrap();
    assert!(loaded.turns.is_empty(), "never dispatched → no turns");
    let meta = loaded
        .meta
        .expect("registry meta even with no conversation");
    assert_registries_loaded(&meta.inventory);
}

fn assert_registries_loaded(inventory: &SessionInventory) {
    let servers = inventory.mcp_servers.as_ref().expect("MCP servers present");
    assert!(
        servers.iter().any(|s| s.name == "tiddly"),
        "configured MCP server missing from inventory: {servers:?}"
    );
    let skills = inventory.skills.as_ref().expect("skills present");
    assert_eq!(
        skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        [
            "chrome-devtools-plugin/troubleshooting",
            "troubleshooting",
            "workspace-only",
        ]
    );
}

#[tokio::test]
async fn cancel_terminates_and_emits_no_terminal() {
    // Antigravity already uses `select!` to tail the transcript on a tick;
    // cancellation is one more arm. The script `hang`s after writing its
    // records, so the turn is still in flight when we fire the token. On
    // cancel the adapter kills the process and ends the stream with NO
    // terminal event (the dispatcher synthesizes `Cancelled`). The
    // timeout-wrapped collect proves the kill actually tore the process down
    // (a failed kill would leave the producer's drain awaiting forever).
    use tokio_util::sync::CancellationToken;

    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "records": [
                {"json": user_record("long running", "2026-05-19T19:00:00Z"), "delay_ms": 0},
            ],
            "stdout": [],
            "hang": true,
        }),
    );

    let token = CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let stream = adapter
        .dispatch(&agent, cwd.path(), "long running", Uuid::now_v7(), options)
        .await
        .expect("dispatch should succeed");

    // Let the adapter spawn `agy`, capture the UUID, and settle into its poll
    // loop, then cancel mid-turn. `hang: true` keeps the turn in flight.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    token.cancel();

    let events: Vec<AdapterEvent> =
        tokio::time::timeout(std::time::Duration::from_secs(15), stream.collect())
            .await
            .expect("stream must end promptly after cancel, not hang");

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnEnd { .. })),
        "adapter must emit no terminal event on cancel; got: {events:?}"
    );
}

/// End-to-end quota path: with the per-dispatch `--log-file` carrying a
/// `RESOURCE_EXHAUSTED` line, the no-answer branch surfaces an authored
/// `HarnessError` quota message instead of the generic "agy exited without
/// producing an answer" fallback. Closes G1 (`docs/harness-behavior.md`).
#[tokio::test]
async fn quota_log_line_surfaces_as_harness_error_quota_message() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            "create_brain_dir": false,
            "stdout": [],
            "exit_code": 0,
            "log_file_content": "E0526 13:59:05.636054  1754 log.go:398] agent executor error: rpc error: code = ResourceExhausted desc = Individual quota reached. Contact your administrator to enable overages. Resets in 143h34m25s.: Individual quota reached. Contact your administrator to enable overages. Resets in 143h34m25s.\n",
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    match outcome(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message,
        } => {
            assert!(
                message.contains("quota exhausted"),
                "authored quota prefix: {message}"
            );
            assert!(
                message.contains("Resets in 143h34m25s"),
                "reset-time tail carried through: {message}"
            );
            assert_eq!(
                message.matches("Individual quota reached").count(),
                1,
                "agy doubles the descriptive sentence; dedup must surface one copy: {message}"
            );
            assert!(
                !message.contains("without producing an answer"),
                "must not fall through to the generic no-answer message: {message}"
            );
        }
        other => panic!("expected HarnessError quota message, got {other:?}"),
    }
}

/// Two concurrent dispatches each scan their own `--log-file` — no
/// cross-attribution. The closed-the-misattribution-hole reason for
/// per-dispatch log isolation (vs. an mtime-windowed default-dir scan)
/// only matters under concurrency, so prove it directly.
#[tokio::test]
async fn concurrent_quota_dispatches_read_their_own_logs() {
    let home_a = tempfile::TempDir::new().unwrap();
    let home_b = tempfile::TempDir::new().unwrap();
    let cwd_a = tempfile::TempDir::new().unwrap();
    let cwd_b = tempfile::TempDir::new().unwrap();
    let adapter_a = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home_a.path());
    let adapter_b = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home_b.path());
    let agent_a = agy_agent();
    let agent_b = agy_agent();

    // Agent A: quota failure. Agent B: a different RPC failure (unknown code,
    // passes through as authored "Antigravity error: …").
    write_script(
        cwd_a.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            "create_brain_dir": false,
            "stdout": [],
            "exit_code": 0,
            "log_file_content": "E0526 13:59:05 log.go:398] rpc error: code = ResourceExhausted desc = quota reached\n",
        }),
    );
    write_script(
        cwd_b.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            "create_brain_dir": false,
            "stdout": [],
            "exit_code": 0,
            "log_file_content": "E0526 13:59:05 log.go:398] rpc error: code = Internal desc = backend exploded\n",
        }),
    );

    let (events_a, events_b) = tokio::join!(
        dispatch(&adapter_a, &agent_a, cwd_a.path(), "a"),
        dispatch(&adapter_b, &agent_b, cwd_b.path(), "b"),
    );

    match outcome(&events_a) {
        TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message,
        } => assert!(
            message.contains("quota exhausted"),
            "A must see its own quota error, not B's Internal: {message}"
        ),
        other => panic!("A: expected quota HarnessError, got {other:?}"),
    }
    match outcome(&events_b) {
        TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message,
        } => {
            assert!(
                message.contains("Antigravity error: ") && message.contains("backend exploded"),
                "B must see its own error's descriptive tail, not A's quota: {message}"
            );
            assert!(
                !message.contains("rpc error: code = "),
                "Go RPC boilerplate is stripped from the unknown-code message: {message}"
            );
            assert!(
                !message.contains("quota exhausted"),
                "B's message must not contain A's quota text: {message}"
            );
        }
        other => panic!("B: expected Internal HarnessError, got {other:?}"),
    }
}

/// Successful turn: the per-dispatch log is left untouched by the producer's
/// scan (only the no-answer branch reads it). Even if the log file is
/// staged with a quota line, a transcript terminal answer takes precedence
/// and the turn completes.
#[tokio::test]
async fn successful_turn_does_not_scan_or_misclassify_from_log() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let agent = agy_agent();
    let uuid = Uuid::new_v4();

    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "records": [
                {"json": user_record("hi", "2026-05-19T19:00:00Z"), "delay_ms": 0},
                {"json": terminal_record("2026-05-19T19:00:01Z", "ack"), "delay_ms": 0},
            ],
            "stdout": [drip("ack", 0)],
            "exit_code": 0,
            "log_file_content": "E0526 13:59:05 log.go:398] rpc error: code = ResourceExhausted desc = should never be surfaced\n",
        }),
    );

    let events = dispatch(&adapter, &agent, cwd.path(), "hi").await;
    assert!(
        matches!(outcome(&events), TurnOutcome::Completed),
        "successful turn must complete; log scan must not run: {:?}",
        outcome(&events)
    );
}

#[tokio::test]
async fn deleted_working_directory_is_reported_as_such_not_as_a_missing_binary() {
    let home = tempfile::TempDir::new().unwrap();
    let deleted = tempfile::TempDir::new().unwrap();
    let cwd = deleted.path().to_path_buf();
    drop(deleted);
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let result = adapter
        .dispatch(
            &agy_agent(),
            &cwd,
            "hello",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await;
    match result {
        Err(DispatchError::WorkingDirectoryMissing(path)) => assert_eq!(path, cwd),
        Err(other) => panic!("expected WorkingDirectoryMissing, got: {other}"),
        Ok(_) => panic!("expected Err(WorkingDirectoryMissing), got Ok"),
    }
}

/// Antigravity ships `/compact` in its binary but behind the remote Unleash
/// flag `enable-compact-slash-command`, which is off. The trait default refuses.
///
/// Defense in depth behind `HarnessKind::supports_manual_compaction`. The flag
/// is *remote*, so this can change without a version bump — when it opens, this
/// test is where the new behavior gets asserted (and note that
/// `--disable-slash-commands`, passed on every Antigravity dispatch, would have
/// to be dropped conditionally even then).
#[tokio::test]
async fn compact_is_refused_as_an_unsupported_operation() {
    let adapter = AntigravityAdapter::with_binary_path("agy");
    let result = adapter
        .compact(
            &agy_agent(),
            Path::new("/tmp"),
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await;

    // `EventStream` is not `Debug`, so unwrap the error by hand.
    let Err(err) = result else {
        panic!("Antigravity must refuse a compaction rather than returning a stream");
    };
    assert!(
        matches!(
            err,
            DispatchError::UnsupportedOperation {
                harness: HarnessKind::Antigravity,
                ..
            }
        ),
        "expected UnsupportedOperation, got {err:?}"
    );
}

/// Antigravity exposes no context accounting, and `--disable-slash-commands` is
/// passed on every dispatch anyway. The trait default refuses.
///
/// Defense in depth behind `HarnessKind::supports_context_report`, guarding the
/// same hazard as the compaction refusal above: a `/context` prompt would be
/// answered by the model with invented figures rather than refused.
#[tokio::test]
async fn context_report_is_refused_as_an_unsupported_operation() {
    let adapter = AntigravityAdapter::with_binary_path("agy");
    let result = adapter
        .context_report(
            &agy_agent(),
            Path::new("/tmp"),
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await;

    // `EventStream` is not `Debug`, so unwrap the error by hand.
    let Err(err) = result else {
        panic!("Antigravity must refuse a context report rather than returning a stream");
    };
    assert!(
        matches!(
            err,
            DispatchError::UnsupportedOperation {
                harness: HarnessKind::Antigravity,
                ..
            }
        ),
        "expected UnsupportedOperation, got {err:?}"
    );
}

// --- a process agy leaves behind holding its outputs ------------------------

/// How long the leftover `sleep` lives: far past [`ENDS_SOON_AFTER_EXIT`], so
/// a turn that waits for it fails that bound.
const LEFTOVER_SECONDS: u64 = 10;

/// The longest a turn may take to end once `agy` has exited and left a process
/// holding its outputs: `agy`'s 0.3 s run, the adapter's one-second post-exit
/// limit, a Stop's two-second grace for a process that ignores SIGTERM, and a
/// wide margin for a loaded machine. Far short of [`LEFTOVER_SECONDS`].
const ENDS_SOON_AFTER_EXIT: std::time::Duration = std::time::Duration::from_secs(7);

/// A `leftover` for the script: a `sleep` holding `holds` ("both", "stdout"
/// or "stderr"), its pid written to `pid_file`.
fn leftover(holds: &str, own_group: bool, pid_file: &Path) -> Value {
    json!({
        "seconds": LEFTOVER_SECONDS,
        "holds": holds,
        "own_group": own_group,
        "pid_file": pid_file.to_str().unwrap(),
    })
}

/// A script that runs 0.3 s and exits after writing `stream` and a terminal
/// answer, leaving `leftover` behind, its own pid written to `agy.pid` in
/// `cwd`. No log line and no prompt-matching transcript record: the stream is
/// the only source of the conversation id.
fn leaving_behind(cwd: &Path, uuid: Uuid, stream: &[Value], leftover: &Value) -> Value {
    json!({
        "conversation_uuid": uuid.to_string(),
        "suppress_conversation_log": true,
        "stream": stream,
        "records": [
            {"json": terminal_record("2026-05-19T19:00:01Z", "ack"), "delay_ms": 0},
        ],
        "exit_delay_ms": 300,
        "exit_code": 0,
        "pid_file_self": agy_pid_file(cwd).to_str().unwrap(),
        "leftover": leftover,
    })
}

fn agy_pid_file(cwd: &Path) -> std::path::PathBuf {
    cwd.join("agy.pid")
}

/// Dispatch, firing a Stop when `stop_once_reaped` is given: the moment the
/// adapter has reaped `agy`, with the leftover whose pid file it names set
/// up. Returns the events and how long the turn took to end.
async fn dispatch_timed(
    adapter: &AntigravityAdapter,
    agent: &AgentRecord,
    cwd: &Path,
    stop_once_reaped: Option<&Path>,
) -> (Vec<AdapterEvent>, std::time::Duration) {
    let token = tokio_util::sync::CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let stream = adapter
        .dispatch(agent, cwd, "hi", Uuid::now_v7(), options)
        .await
        .expect("dispatch should succeed");
    let stopper = stop_once_reaped.map(|leftover_pid_file| {
        let (agy, leftover) = (agy_pid_file(cwd), leftover_pid_file.to_owned());
        tokio::spawn(async move {
            let reaped = once_reaped(&agy, &leftover).await;
            token.cancel();
            reaped
        })
    });
    let events = tokio::time::timeout(std::time::Duration::from_secs(30), stream.collect())
        .await
        .expect("the turn ended within 30 s");
    let took = started.elapsed();
    if let Some(stopper) = stopper {
        assert!(
            stopper.await.unwrap(),
            "the Stop came once agy was reaped, with the leftover set up"
        );
    }
    (events, took)
}

/// Wait until the leftover has written its pid and `agy`, whose pid is in
/// `agy_pid_file`, is gone: reaped by the adapter, the only process that
/// waits for it, since an exited process that has not been reaped still
/// answers a signal check. Polled tightly, so a Stop that follows lands well
/// inside the post-exit limit. `false` if that never happened. A runtime
/// stalled for most of that limit can still put the Stop past it, and the
/// turn then ends normally and the test fails: these tests depend on timing
/// under extreme load, since the gate that removes it is test-only code an
/// integration test cannot reach. The adapter's unit tests hold the producer
/// at the exit instead.
async fn once_reaped(agy_pid_file: &Path, leftover_pid_file: &Path) -> bool {
    for _ in 0..2000 {
        if leftover_pid_file.exists()
            && let Some(agy) = read_pid(agy_pid_file)
            && nix::sys::signal::kill(agy, None).is_err()
        {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    false
}

fn read_pid(pid_file: &Path) -> Option<nix::unistd::Pid> {
    let pid = std::fs::read_to_string(pid_file).ok()?;
    Some(nix::unistd::Pid::from_raw(pid.trim().parse().ok()?))
}

/// Whether the leftover whose pid is in `pid_file` is still running.
fn leftover_alive(pid_file: &Path) -> bool {
    let pid = read_pid(pid_file).expect("the leftover wrote its pid");
    nix::sys::signal::kill(pid, None).is_ok()
}

/// Whether the leftover is still running half a second from now. A check
/// made once cannot tell: a killed leftover answers it until the system
/// reaps it.
async fn leftover_keeps_running(pid_file: &Path) -> bool {
    for _ in 0..50 {
        if !leftover_alive(pid_file) {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    true
}

/// Whether the leftover is gone within a few seconds: once killed it lingers
/// until the system reaps it, having outlived the process that started it.
async fn leftover_ends(pid_file: &Path) -> bool {
    for _ in 0..300 {
        if !leftover_alive(pid_file) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    false
}

/// Kill the leftover if it is still running: the test started it.
fn end_leftover(pid_file: &Path) {
    if let Ok(pid) = std::fs::read_to_string(pid_file) {
        let pid = nix::unistd::Pid::from_raw(pid.trim().parse().unwrap());
        let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL);
    }
}

fn has_turn_end(events: &[AdapterEvent]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, AdapterEvent::TurnEnd { .. }))
}

#[tokio::test]
async fn a_first_turn_ends_soon_after_agy_exits_though_a_child_holds_its_outputs() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let pid_file = cwd.path().join("leftover.pid");
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    write_script(
        cwd.path(),
        &leaving_behind(
            cwd.path(),
            uuid,
            &[init_event(uuid), result_event("SUCCESS", None)],
            &leftover("both", false, &pid_file),
        ),
    );

    let (events, took) = dispatch_timed(&adapter, &agy_agent(), cwd.path(), None).await;
    let alive = leftover_keeps_running(&pid_file).await;
    end_leftover(&pid_file);
    assert_eq!(captured_uuid(&events), Some(uuid));
    assert!(matches!(outcome(&events), TurnOutcome::Completed));
    assert!(took < ENDS_SOON_AFTER_EXIT, "took {took:?}");
    assert!(
        alive,
        "a normal exit leaves what agy started running, in its group too"
    );
}

#[tokio::test]
async fn a_resumed_turn_ends_soon_after_agy_exits_though_a_child_holds_its_outputs() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let pid_file = cwd.path().join("leftover.pid");
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    write_script(
        cwd.path(),
        &leaving_behind(
            cwd.path(),
            uuid,
            &[init_event(uuid), result_event("SUCCESS", None)],
            &leftover("both", false, &pid_file),
        ),
    );

    let (events, took) =
        dispatch_timed(&adapter, &agy_agent_resuming(uuid), cwd.path(), None).await;
    end_leftover(&pid_file);
    assert_eq!(
        captured_uuid(&events),
        None,
        "a plain resume re-emits nothing"
    );
    assert!(matches!(outcome(&events), TurnOutcome::Completed));
    assert!(took < ENDS_SOON_AFTER_EXIT, "took {took:?}");
}

#[tokio::test]
async fn a_first_turn_without_an_id_fails_soon_after_agy_exits_though_a_child_holds_stdout() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let pid_file = cwd.path().join("leftover.pid");
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    // No `init`: nothing names the conversation.
    write_script(
        cwd.path(),
        &leaving_behind(
            cwd.path(),
            uuid,
            &[result_event("SUCCESS", None)],
            &leftover("stdout", false, &pid_file),
        ),
    );

    let (events, took) = dispatch_timed(&adapter, &agy_agent(), cwd.path(), None).await;
    end_leftover(&pid_file);
    match outcome(&events) {
        TurnOutcome::Failed { message, .. } => {
            assert!(message.contains("cannot be resumed"), "{message}");
        }
        other => panic!("expected the unresumable failure, got {other:?}"),
    }
    assert!(took < ENDS_SOON_AFTER_EXIT, "took {took:?}");
}

#[tokio::test]
async fn a_stop_after_agy_exits_kills_the_child_holding_its_outputs() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let pid_file = cwd.path().join("leftover.pid");
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    write_script(
        cwd.path(),
        &leaving_behind(
            cwd.path(),
            uuid,
            &[init_event(uuid), result_event("SUCCESS", None)],
            &leftover("both", false, &pid_file),
        ),
    );

    // Once `agy` is reaped the adapter no longer knows its pid, and the
    // leftover still holds stdout, so the read loop is waiting on it.
    let (events, took) = dispatch_timed(&adapter, &agy_agent(), cwd.path(), Some(&pid_file)).await;
    let ended = leftover_ends(&pid_file).await;
    end_leftover(&pid_file);
    assert!(
        !has_turn_end(&events),
        "a stopped turn ends with no terminal"
    );
    assert!(ended, "the Stop killed the child agy left behind");
    assert!(took < ENDS_SOON_AFTER_EXIT, "took {took:?}");
}

/// The Stop's SIGTERM is not the end of it: a leftover that ignores SIGTERM
/// is killed once the grace for the group to empty runs out. Logs one
/// warning that stderr was still held, harmless: by the time the adapter
/// looks again the SIGKILL has closed it.
#[tokio::test]
async fn a_stop_after_agy_exits_kills_a_child_that_ignores_sigterm() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let pid_file = cwd.path().join("leftover.pid");
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    let mut stubborn = leftover("both", false, &pid_file);
    stubborn["ignore_term"] = json!(true);
    write_script(
        cwd.path(),
        &leaving_behind(
            cwd.path(),
            uuid,
            &[init_event(uuid), result_event("SUCCESS", None)],
            &stubborn,
        ),
    );

    let (events, took) = dispatch_timed(&adapter, &agy_agent(), cwd.path(), Some(&pid_file)).await;
    let ended = leftover_ends(&pid_file).await;
    end_leftover(&pid_file);
    assert!(
        !has_turn_end(&events),
        "a stopped turn ends with no terminal"
    );
    assert!(ended, "the Stop killed the child that ignored SIGTERM");
    assert!(
        took >= switchboard_harness::subprocess::TERMINATE_GRACE,
        "the child outlived the SIGTERM, so the grace ran out: took {took:?}"
    );
    assert!(took < ENDS_SOON_AFTER_EXIT, "took {took:?}");
}

#[tokio::test]
async fn a_child_that_left_agys_process_group_still_cannot_hold_the_turn_open() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let pid_file = cwd.path().join("leftover.pid");
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    write_script(
        cwd.path(),
        &leaving_behind(
            cwd.path(),
            uuid,
            &[init_event(uuid), result_event("SUCCESS", None)],
            &leftover("both", true, &pid_file),
        ),
    );

    let (events, took) = dispatch_timed(&adapter, &agy_agent(), cwd.path(), None).await;
    let alive = leftover_alive(&pid_file);
    end_leftover(&pid_file);
    assert!(matches!(outcome(&events), TurnOutcome::Completed));
    assert!(took < ENDS_SOON_AFTER_EXIT, "took {took:?}");
    assert!(alive, "a normal exit leaves what agy started running");
}

/// Stress coverage, not proof: `agy` writes its stream and exits while the
/// read loop gets no time to read: this test holds its single-threaded
/// runtime still meanwhile, as a starved machine would. When it lets go, the
/// lines and the poll tick that sees the exit are ready at once, so in a share
/// of rounds the exit is seen first. The lines must survive that order, as
/// they did not when a first turn with no conversation id yet stopped reading
/// at the exit. Which order a round takes is up to the runtime; the reader's
/// unit tests in `subprocess.rs` pin the reads themselves.
#[tokio::test]
async fn lines_written_just_before_exit_survive_an_exit_seen_before_they_are_read() {
    for round in 0..20 {
        let home = tempfile::TempDir::new().unwrap();
        let cwd = tempfile::TempDir::new().unwrap();
        let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
        let uuid = Uuid::new_v4();
        write_script(
            cwd.path(),
            &json!({
                "conversation_uuid": uuid.to_string(),
                "suppress_conversation_log": true,
                "stream": [
                    {"json": init_event(uuid)["json"], "delay_ms": 150},
                    result_event("SUCCESS", None),
                ],
                "records": [
                    {"json": terminal_record("2026-05-19T19:00:01Z", "ack"), "delay_ms": 0},
                ],
                "exit_code": 0,
            }),
        );

        let stream = adapter
            .dispatch(
                &agy_agent(),
                cwd.path(),
                "hi",
                Uuid::now_v7(),
                DispatchOptions::default(),
            )
            .await
            .expect("dispatch should succeed");
        // Let the read loop start and wait on the pipe, then hold the runtime
        // while `agy` writes and exits.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        std::thread::sleep(std::time::Duration::from_millis(300));
        let events: Vec<AdapterEvent> =
            tokio::time::timeout(std::time::Duration::from_secs(30), stream.collect())
                .await
                .expect("the turn ended within 30 s");
        assert_eq!(captured_uuid(&events), Some(uuid), "round {round}");
        assert!(
            matches!(outcome(&events), TurnOutcome::Completed),
            "round {round}: {:?}",
            outcome(&events)
        );
    }
}

/// A wiring check, not proof of the post-exit read: a resume whose
/// conversation expired, with a child left holding stderr. The fork's
/// "conversation not found" line is read from stderr long before the
/// post-exit limit, so this passes whether or not the limit's last read
/// works; `finishing_stderr_takes_the_lines_its_drain_never_got_to_read` in
/// the adapter's unit tests covers that read. This shows the adapter's stderr
/// still reaches the fork-and-heal check through the drain it now owns.
#[tokio::test]
async fn a_forked_resume_heals_though_a_child_holds_stderr() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let pid_file = cwd.path().join("leftover.pid");
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let stale = Uuid::new_v4();
    let forked = Uuid::new_v4();
    let mut script = leaving_behind(
        cwd.path(),
        forked,
        &[init_event(forked), result_event("SUCCESS", None)],
        &leftover("stderr", false, &pid_file),
    );
    script["warning_not_found"] = json!(stale.to_string());
    write_script(cwd.path(), &script);

    let (events, took) =
        dispatch_timed(&adapter, &agy_agent_resuming(stale), cwd.path(), None).await;
    end_leftover(&pid_file);
    assert_eq!(
        captured_uuid(&events),
        Some(forked),
        "the locator heals to the forked conversation"
    );
    assert!(
        matches!(outcome(&events), TurnOutcome::Completed),
        "{:?}",
        outcome(&events)
    );
    assert!(took < ENDS_SOON_AFTER_EXIT, "took {took:?}");
}

// --- commands agy runs on terminals of their own ----------------------------

/// How long the fixture command's worker sleeps: long enough that the
/// command cannot end on its own before a Stop's cleanup reaches it.
#[cfg(target_os = "macos")]
const COMMAND_SECONDS: u64 = 30;

/// Where the fixture's command shell and its worker write their pids, and
/// the file `fake_agy` creates once it has checked the worker leads a process
/// group of its own.
#[cfg(target_os = "macos")]
struct CommandFiles {
    shell: std::path::PathBuf,
    worker: std::path::PathBuf,
    ready: std::path::PathBuf,
}

#[cfg(target_os = "macos")]
fn command_files(cwd: &Path) -> CommandFiles {
    CommandFiles {
        shell: cwd.join("shell.pid"),
        worker: cwd.join("worker.pid"),
        ready: cwd.join("command.ready"),
    }
}

/// A `command_shell` for the script: a shell that runs a command as `agy`
/// does, leading its own session on a terminal of its own, outside `agy`'s
/// process group, with a worker in a process group of its own. With
/// `after_term`, `fake_agy` holds SIGTERM and starts the shell once it
/// arrives.
#[cfg(target_os = "macos")]
fn command_shell(cwd: &Path, after_term: bool) -> Value {
    let files = command_files(cwd);
    json!({
        "seconds": COMMAND_SECONDS,
        "shell_pid_file": files.shell.to_str().unwrap(),
        "worker_pid_file": files.worker.to_str().unwrap(),
        "ready_file": files.ready.to_str().unwrap(),
        "after_term": after_term,
    })
}

/// Whether the command's shell and its worker are both gone within a few
/// seconds, once `fake_agy` reports the command ready.
#[cfg(target_os = "macos")]
async fn command_ends(cwd: &Path) -> (bool, bool) {
    let files = command_files(cwd);
    wait_for_file(&files.ready).await;
    (
        leftover_ends(&files.shell).await,
        leftover_ends(&files.worker).await,
    )
}

/// Wait up to 15 s for `fake_agy` to create `path`.
async fn wait_for_file(path: &Path) {
    for _ in 0..1500 {
        if path.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("{} never appeared", path.display());
}

/// Dispatch a turn whose `agy` hangs, Stop it once `ready` exists, and
/// return its events.
async fn stop_once(adapter: &AntigravityAdapter, cwd: &Path, ready: &Path) -> Vec<AdapterEvent> {
    let token = tokio_util::sync::CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let stream = adapter
        .dispatch(&agy_agent(), cwd, "hi", Uuid::now_v7(), options)
        .await
        .expect("dispatch should succeed");
    wait_for_file(ready).await;
    token.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(30), stream.collect())
        .await
        .expect("the stopped turn ended within 30 s")
}

/// `agy` runs each command as a shell leading its own session on a terminal
/// of its own, outside the process group a Stop signals, and the shell
/// outlives `agy`. A Stop must still end it, and the process group a process
/// under it made.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_stop_ends_a_command_agy_runs_on_its_own_terminal() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [init_event(uuid)],
            "command_shell": command_shell(cwd.path(), false),
            "hang": true,
        }),
    );

    let events = stop_once(&adapter, cwd.path(), &command_files(cwd.path()).ready).await;
    let (shell_ended, worker_ended) = command_ends(cwd.path()).await;
    assert!(
        !has_turn_end(&events),
        "a stopped turn ends with no terminal: {events:?}"
    );
    assert!(shell_ended, "the Stop ended the command's shell");
    assert!(
        worker_ended,
        "the Stop ended the worker in a group of its own"
    );
}

/// The adapter lists processes until `agy` exits, so a command `agy` starts
/// after the Stop's SIGTERM is ended too.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_stop_ends_a_command_agy_starts_while_it_exits() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let ready = cwd.path().join("agy.pid");
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [init_event(uuid)],
            "pid_file_self": ready.to_str().unwrap(),
            "command_shell": command_shell(cwd.path(), true),
            "hang": true,
        }),
    );

    let events = stop_once(&adapter, cwd.path(), &ready).await;
    let (shell_ended, worker_ended) = command_ends(cwd.path()).await;
    assert!(
        !has_turn_end(&events),
        "a stopped turn ends with no terminal: {events:?}"
    );
    assert!(
        shell_ended,
        "the Stop ended the shell agy started after SIGTERM"
    );
    assert!(worker_ended, "the Stop ended that shell's worker");
}

/// The auth fast-fail kills `agy` the way a Stop does, so it ends the
/// commands `agy` runs on terminals of their own too.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_auth_fast_fail_ends_a_command_agy_runs_on_its_own_terminal() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": Uuid::new_v4().to_string(),
            "create_brain_dir": false,
            "command_shell": command_shell(cwd.path(), false),
            "stderr": [drip("Authentication required. Please visit the URL to log in:", 0)],
            "hang": true,
        }),
    );

    let events = tokio::time::timeout(
        FAST_FAIL_HANG_GUARD,
        dispatch(&adapter, &agy_agent(), cwd.path(), "hi"),
    )
    .await
    .expect("the auth line must force-kill agy");
    let (shell_ended, worker_ended) = command_ends(cwd.path()).await;
    assert!(
        matches!(
            outcome(&events),
            TurnOutcome::Failed {
                kind: FailureKind::AuthFailure,
                ..
            }
        ),
        "{:?}",
        outcome(&events)
    );
    assert!(shell_ended, "the fast-fail ended the command's shell");
    assert!(worker_ended, "the fast-fail ended the command's worker");
}

/// A child `agy` moved to a process group of its own, but not to a session
/// of its own, is not a command shell: a Stop leaves it running.
#[tokio::test]
async fn a_stop_leaves_running_a_child_agy_moved_to_a_group_of_its_own() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let pid_file = cwd.path().join("leftover.pid");
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [init_event(uuid)],
            "leftover": leftover("both", true, &pid_file),
            "hang": true,
        }),
    );

    let events = stop_once(&adapter, cwd.path(), &pid_file).await;
    let alive = leftover_keeps_running(&pid_file).await;
    end_leftover(&pid_file);
    assert!(
        !has_turn_end(&events),
        "a stopped turn ends with no terminal: {events:?}"
    );
    assert!(
        alive,
        "the Stop left the child in a group of its own running"
    );
}

/// `agy --bg-updater`, `agy`'s auto-updater, leads a session of its own with
/// no terminal and is meant to outlive `agy`: a Stop leaves such a child
/// running.
#[tokio::test]
async fn a_stop_leaves_running_a_session_leader_agy_started_without_a_terminal() {
    let home = tempfile::TempDir::new().unwrap();
    let cwd = tempfile::TempDir::new().unwrap();
    let pid_file = cwd.path().join("updater.pid");
    let adapter = AntigravityAdapter::with_binary_and_home(FAKE_AGY, home.path());
    let uuid = Uuid::new_v4();
    write_script(
        cwd.path(),
        &json!({
            "conversation_uuid": uuid.to_string(),
            "stream": [init_event(uuid)],
            "leftover": {
                "seconds": LEFTOVER_SECONDS,
                "holds": "both",
                "own_session": true,
                "pid_file": pid_file.to_str().unwrap(),
            },
            "hang": true,
        }),
    );

    let events = stop_once(&adapter, cwd.path(), &pid_file).await;
    let alive = leftover_keeps_running(&pid_file).await;
    end_leftover(&pid_file);
    assert!(
        !has_turn_end(&events),
        "a stopped turn ends with no terminal: {events:?}"
    );
    assert!(
        alive,
        "the Stop left the session leader with no terminal running"
    );
}
