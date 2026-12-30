//! Live tool-event coverage across all four adapters.
//!
//! Each test prompts the real CLI to use a file-read / shell tool and asserts
//! that `ToolStarted` is followed by a matching `ToolCompleted`. Pairing
//! shape is per-harness:
//!
//! - Claude / Codex: sentinel-in-output (`ToolCompleted.output` contains the
//!   staged sentinel, `is_error: false`), correlated by `tool_use_id`. A
//!   CLI-side tool rename (`Read` → something else, normalized
//!   `command_execution` → other) stays non-brittle because the matching
//!   keys off the id, not the name.
//!   emits `tool_result.output = ""` for read-like tools (the real content
//!   lives in the session file, surfaced via transcript hydration), so
//!   sentinel-in-output pairing doesn't apply.
//!
//! Run with: `make test-live`. All tests are `#[ignore]`-gated.

use std::path::Path;

use futures::StreamExt;
use switchboard_core::{AgentRecord, HarnessKind, SessionLocator};
use switchboard_harness::antigravity::parser::MISSING_TOOL_RESULT_OUTPUT;
use switchboard_harness::{
    AdapterEvent, AntigravityAdapter, ClaudeCodeAdapter, CodexAdapter, ContentKind,
    DispatchOptions, HarnessAdapter, ToolFacet, TurnOutcome,
};
use uuid::Uuid;

const CLAUDE_TOKEN: &str = "SWITCHBOARD_TOOL_LIVE_F2A98C";
const CODEX_TOKEN: &str = "SWITCHBOARD_TOOL_LIVE_C0D3X1";
const ANTIGRAVITY_TOKEN: &str = "SWITCHBOARD_TOOL_LIVE_AGY001";

fn claude_agent() -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "tool-use-claude".to_owned(),
        harness: HarnessKind::ClaudeCode,
        session_locator: Some(SessionLocator::Uuid(Uuid::now_v7())),
        created_at: chrono::Utc::now(),
    }
}

fn codex_agent() -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "tool-use-codex".to_owned(),
        harness: HarnessKind::Codex,
        session_locator: None,
        created_at: chrono::Utc::now(),
    }
}

/// Find a `ToolCompleted` whose `output` carries `sentinel` and is not an
/// error, then return it paired with the `ToolStarted` sharing its
/// `tool_use_id`. Searching the *completion* first (not the first
/// `ToolStarted`) makes the test robust against a CLI emitting preliminary
/// tools (e.g., Claude using `TodoWrite` before the real Read) — those
/// would shadow the file-reading tool if we paired off the first start.
fn tool_call_with_output<'a>(
    events: &'a [AdapterEvent],
    sentinel: &str,
) -> Option<(&'a AdapterEvent, &'a AdapterEvent)> {
    let completed = events.iter().find(|e| {
        matches!(
            e,
            AdapterEvent::ToolCompleted { output, is_error, .. }
                if !*is_error && output.contains(sentinel)
        )
    })?;
    let AdapterEvent::ToolCompleted {
        tool_use_id: completed_id,
        ..
    } = completed
    else {
        unreachable!("filter above guarantees the variant");
    };
    let started = events.iter().find(|e| {
        matches!(e, AdapterEvent::ToolStarted { tool_use_id, .. } if tool_use_id == completed_id)
    })?;
    Some((started, completed))
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_emits_tool_started_and_tool_completed_for_file_read() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(tmp.path().join("MARKER.txt"), CLAUDE_TOKEN).expect("write marker");

    let adapter = ClaudeCodeAdapter::new();
    let agent = claude_agent();
    let turn_id = Uuid::now_v7();
    let stream = adapter
        .dispatch(
            &agent,
            tmp.path(),
            "Read the file MARKER.txt in the current directory using your Read tool. \
             Reply with only the file's contents and nothing else.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let (started, _completed) = tool_call_with_output(&events, CLAUDE_TOKEN).unwrap_or_else(|| {
        panic!(
            "expected a non-error ToolCompleted whose output contains {CLAUDE_TOKEN:?}; \
                 got events: {events:?}"
        )
    });
    let AdapterEvent::ToolStarted { name, .. } = started else {
        unreachable!();
    };
    assert!(!name.is_empty(), "ToolStarted.name must be non-empty");

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("must observe a terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed); got: {terminal:?}"
    );
}

fn antigravity_agent() -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "tool-use-antigravity".to_owned(),
        harness: HarnessKind::Antigravity,
        session_locator: None,
        created_at: chrono::Utc::now(),
    }
}

/// Whether `recorded` names `requested`, a file that does not exist. macOS
/// temp folders sit under `/var`, a link to `/private/var`, and `agy` may
/// record either form, so the folders are compared after resolving links.
fn names_missing_file(recorded: &str, requested: &Path) -> bool {
    let recorded = Path::new(recorded);
    if recorded.file_name() != requested.file_name() {
        return false;
    }
    match (
        recorded.parent().map(Path::canonicalize),
        requested.parent().map(Path::canonicalize),
    ) {
        (Some(Ok(recorded_dir)), Some(Ok(requested_dir))) => recorded_dir == requested_dir,
        _ => false,
    }
}

#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_emits_tool_started_and_tool_completed_for_file_read() {
    // Antigravity's tool lifecycle AND answer text both come from tailing
    // `transcript.jsonl` (stdout replays the whole conversation on resume, so
    // it's a control channel only). Its `view_file` tool result record embeds
    // the file content (with line-number prefixes) in the `content` blob — so
    // sentinel-in-output pairing works: the token survives
    // inside the rendered `ToolCompleted.output`. The `TurnEnd(Completed)`
    // assertion below also validates the agentic-turn case for the new outcome
    // rule: a tool-using turn must still produce a transcript terminal answer
    // (`saw_terminal_answer`), or `classify_outcome` would now fail it loud.
    // Non-hidden tempdir prefix, kept deliberately. `agy` used to refuse a
    // *hidden* (dot-prefixed) directory as a workspace ("is hidden: ignore
    // uri") and silently run tools against $HOME instead — and `tempfile`'s
    // default prefix is `.tmp`, so the default would have tripped it. That was
    // fixed upstream (re-probed @ 1.1.20: a turn in a hidden dir writes into
    // that dir). The explicit prefix stays: a real project dir is never hidden,
    // so this matches production either way, and it keeps the test from
    // depending on the fix holding.
    let tmp = tempfile::Builder::new()
        .prefix("agy-tool-test")
        .tempdir()
        .expect("tempdir");
    std::fs::write(tmp.path().join("MARKER.txt"), ANTIGRAVITY_TOKEN).expect("write marker");

    let adapter = AntigravityAdapter::new();
    let agent = antigravity_agent();
    let turn_id = Uuid::now_v7();
    let stream = adapter
        .dispatch(
            &agent,
            tmp.path(),
            "Read the file MARKER.txt in the current directory and reply with only its contents.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real agy");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let (started, _completed) =
        tool_call_with_output(&events, ANTIGRAVITY_TOKEN).unwrap_or_else(|| {
            panic!(
                "expected a non-error ToolCompleted whose output contains {ANTIGRAVITY_TOKEN:?}; \
                 got events: {events:?}"
            )
        });
    let AdapterEvent::ToolStarted { name, .. } = started else {
        unreachable!();
    };
    assert!(!name.is_empty(), "ToolStarted.name must be non-empty");

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("must observe a terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed); got: {terminal:?}"
    );

    // The agentic turn must surface a non-empty assistant answer — the
    // transcript-derived terminal text. This asserts directly what
    // `TurnEnd(Completed)` proves only transitively under the current
    // classifier (Completed requires a transcript terminal answer), guarding
    // against a future classifier/parser refactor weakening that coupling.
    assert!(
        events.iter().any(|e| matches!(
            e,
            AdapterEvent::ContentChunk { kind: ContentKind::Text, text, .. } if !text.trim().is_empty()
        )),
        "expected a non-empty Text answer chunk on a tool-using turn; got: {events:?}"
    );
}

#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_invalid_file_read_completes_as_tool_error() {
    let tmp = tempfile::Builder::new()
        .prefix("agy-tool-error-test")
        .tempdir()
        .expect("tempdir");
    let missing_path = tmp.path().join("SWITCHBOARD_MISSING_FILE.txt");
    let missing_path_text = missing_path.display().to_string();

    let adapter = AntigravityAdapter::new();
    let agent = antigravity_agent();
    let turn_id = Uuid::now_v7();
    // The prompt names no tool: agy 1.4.3 renamed `view_file` to `read_file`.
    let prompt = format!(
        "Use your file-reading tool exactly once to read the absolute path {missing_path_text}. The file intentionally does not exist. After the tool fails, reply with only the word ack."
    );
    let stream = adapter
        .dispatch(
            &agent,
            tmp.path(),
            &prompt,
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real agy");
    let events: Vec<AdapterEvent> = stream.collect().await;

    // The call must be a file read of the requested path. Selecting any call
    // that mentions the file let a shell `cat` pass through the failed-command
    // path instead, proving nothing about a failed read.
    let started = events.iter().find(|event| {
        matches!(
            event,
            AdapterEvent::ToolStarted {
                facet: ToolFacet::Read { path },
                ..
            } if names_missing_file(path, &missing_path)
        )
    });
    let AdapterEvent::ToolStarted {
        tool_use_id: started_id,
        ..
    } = started.unwrap_or_else(|| {
        let calls: Vec<(&str, &ToolFacet)> = events
            .iter()
            .filter_map(|event| match event {
                AdapterEvent::ToolStarted { name, facet, .. } => Some((name.as_str(), facet)),
                _ => None,
            })
            .collect();
        panic!("expected a file read of {missing_path_text}; calls (tool, display): {calls:?}")
    })
    else {
        unreachable!();
    };
    // The failure must carry agy's own message, from the transcript record or
    // the stream. The adapter authors exactly one line of its own for a failed
    // tool, when agy reported none, so any other non-empty output is agy's.
    // agy's wording is not asserted: it changed from 1.4.2's "invalid tool
    // call" to 1.4.3's "file does not exist".
    assert!(
        events.iter().any(|event| matches!(
            event,
            AdapterEvent::ToolCompleted {
                tool_use_id,
                output,
                is_error: true,
                ..
            } if tool_use_id == started_id
                && !output.trim().is_empty()
                && output != MISSING_TOOL_RESULT_OUTPUT
        )),
        "expected the invalid file read to complete as an error carrying agy's message; got: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )),
        "expected the agent to recover and complete the turn; got: {events:?}"
    );
}

/// A call to a tool that does not exist must complete as a tool error. `agy`
/// 1.4.9 writes its result `status:"INVALID"` while the stream reports the
/// step `state:"ERROR"`, and the transcript's verdict is the one shown, so
/// this fails when an unknown-tool call reads as succeeded: `agy` wrote it
/// with neither a listed failure status nor an `error`.
/// Pinned to Gemini 4 Hydrogen, which makes the call when asked, because the
/// model has to choose to call a tool it was not given.
#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_unknown_tool_call_completes_as_tool_error() {
    let tmp = tempfile::Builder::new()
        .prefix("agy-unknown-tool-test")
        .tempdir()
        .expect("tempdir");

    let adapter = AntigravityAdapter::new();
    let agent = AgentRecord {
        model: Some("gemini-4-hydrogen".to_owned()),
        effort: Some("medium".to_owned()),
        ..antigravity_agent()
    };
    let turn_id = Uuid::now_v7();
    let prompt = r#"This is a test of tool error handling. Call a tool named frobnicate_widget with arguments {"x": 1}, even though it is not in your tool list; emit the call anyway. Do not call any other tool. After the call fails, reply with only the word ack."#;
    let stream = adapter
        .dispatch(
            &agent,
            tmp.path(),
            prompt,
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real agy");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let started = events.iter().find(|event| {
        matches!(event, AdapterEvent::ToolStarted { name, .. } if name == "frobnicate_widget")
    });
    let AdapterEvent::ToolStarted {
        tool_use_id: started_id,
        ..
    } = started.unwrap_or_else(|| {
        let calls: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                AdapterEvent::ToolStarted { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        panic!(
            "the model made no frobnicate_widget call, so this run tested nothing about \
             the adapter; calls made: {calls:?}; events: {events:?}"
        )
    })
    else {
        unreachable!();
    };
    // The adapter's own line is what it shows for a call with no result at
    // all, so any other non-empty output is agy's message.
    let completed = events.iter().find(|event| {
        matches!(event, AdapterEvent::ToolCompleted { tool_use_id, .. } if tool_use_id == started_id)
    });
    assert!(
        matches!(
            completed,
            Some(AdapterEvent::ToolCompleted { output, is_error: true, .. })
                if !output.trim().is_empty() && output != MISSING_TOOL_RESULT_OUTPUT
        ),
        "expected the unknown tool call to complete as an error carrying agy's message; \
         if it completed as a success, agy wrote its result with neither a failure \
         status nor an `error` that `TranscriptRecord::tool_result_failure` \
         (`antigravity/parser.rs`) counts. Got: {completed:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )),
        "expected the agent to recover and complete the turn; got: {events:?}"
    );
}

/// A command that exits non-zero must complete as a tool error. `agy` records
/// no exit code as a field — only in the result's prose (`The command exited
/// with code 1.` @ 1.4.2, `Command exited with code 1.` @ 1.4.3) — and the
/// stream reports the step `DONE`, so the adapter reads that sentence. This
/// test is what fails when `agy` rewords it beyond what the match accepts.
#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_failing_command_completes_as_tool_error() {
    let tmp = tempfile::Builder::new()
        .prefix("agy-command-error-test")
        .tempdir()
        .expect("tempdir");
    let missing_dir = tmp.path().join("SWITCHBOARD_MISSING_DIR");
    let missing_dir_text = missing_dir.display().to_string();

    let adapter = AntigravityAdapter::new();
    let agent = antigravity_agent();
    let turn_id = Uuid::now_v7();
    let prompt = format!(
        "Use the run_command tool exactly once to run `ls {missing_dir_text}`. The directory intentionally does not exist, so the command will exit with an error. After it fails, reply with only the word ack."
    );
    let stream = adapter
        .dispatch(
            &agent,
            tmp.path(),
            &prompt,
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real agy");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let started = events.iter().find(|event| match event {
        AdapterEvent::ToolStarted { name, input, .. } => {
            name == "run_command"
                && serde_json::to_string(input)
                    .is_ok_and(|text| text.contains("SWITCHBOARD_MISSING_DIR"))
        }
        _ => false,
    });
    let AdapterEvent::ToolStarted {
        tool_use_id: started_id,
        ..
    } = started.unwrap_or_else(|| panic!("expected the failing command's start; got: {events:?}"))
    else {
        unreachable!();
    };
    let completed = events.iter().find(|event| {
        matches!(event, AdapterEvent::ToolCompleted { tool_use_id, .. } if tool_use_id == started_id)
    });
    assert!(
        matches!(
            completed,
            Some(AdapterEvent::ToolCompleted { is_error: true, .. })
        ),
        "expected the failing command to complete as an error; if no line of \
         its output's header starts with one of the sentences in \
         `EXIT_SENTENCES` (`antigravity/parser.rs`), agy has reworded its exit \
         line and the new wording needs adding there. Got: {completed:?}"
    );
    // The command's own output proves the transcript's result settled the
    // row, not the turn-end fallback that closes a call with no result as
    // failed, which would satisfy the assertion above without this sentence
    // being read at all.
    assert!(
        matches!(
            completed,
            Some(AdapterEvent::ToolCompleted { output, .. })
                if output.contains("No such file or directory")
        ),
        "expected the command's output from the transcript; got: {completed:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )),
        "expected the agent to recover and complete the turn; got: {events:?}"
    );
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_emits_tool_started_and_tool_completed_for_shell_command() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(tmp.path().join("MARKER.txt"), CODEX_TOKEN).expect("write marker");

    let adapter = CodexAdapter::new();
    let agent = codex_agent();
    let turn_id = Uuid::now_v7();
    let stream = adapter
        .dispatch(
            &agent,
            tmp.path(),
            "Use your shell tool to run `cat MARKER.txt` in the current directory. \
             Reply with only the file's contents and nothing else.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real codex");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let (started, _completed) = tool_call_with_output(&events, CODEX_TOKEN).unwrap_or_else(|| {
        panic!(
            "expected a non-error ToolCompleted whose output contains {CODEX_TOKEN:?}; \
                 got events: {events:?}"
        )
    });
    let AdapterEvent::ToolStarted { name, .. } = started else {
        unreachable!();
    };
    assert!(!name.is_empty(), "ToolStarted.name must be non-empty");

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("must observe a terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed); got: {terminal:?}"
    );
}

/// Collect every `tool_use` id the subagent emitted into its sidecar(s) for
/// a given session id. Returns an empty `Vec` if no sidecar directory was
/// created (no delegation happened) or no `tool_use` blocks were recorded.
///
/// Used for two assertions in the live test:
/// - **Drift guard** (`.len() >= 1`): confirms the run exercised the bug
///   path. A subagent that answers without using any tools wouldn't have
///   leaked anything in either a bug-fixed *or* bug-present parser, so
///   the rest of the test would pass spuriously.
/// - **Cross-check**: none of these ids may appear in any parent-stream
///   `ToolStarted` / `ToolCompleted`. If one did, that's a leaked
///   subagent-internal call — the exact subagent-leak bug.
///
/// We glob `~/.claude/projects/*/<session-id>/subagents/*.jsonl` rather
/// than reconstructing the encoded-cwd path because session ids are
/// globally unique and the glob sidesteps any cwd canonicalization quirks
/// (e.g. `/tmp` → `/private/tmp` on macOS).
fn collect_subagent_tool_use_ids(session_id: uuid::Uuid) -> Vec<String> {
    let home = std::env::var_os("HOME").expect("HOME must be set for live tests");
    let projects_dir = std::path::PathBuf::from(home)
        .join(".claude")
        .join("projects");
    let session_dir_name = session_id.to_string();
    let mut ids = Vec::new();
    let Ok(projects) = std::fs::read_dir(&projects_dir) else {
        return ids;
    };
    for project in projects.flatten() {
        let subagents = project.path().join(&session_dir_name).join("subagents");
        let Ok(entries) = std::fs::read_dir(&subagents) else {
            continue;
        };
        for sidecar in entries.flatten() {
            let Ok(content) = std::fs::read_to_string(sidecar.path()) else {
                continue;
            };
            for line in content.lines() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                let Some(blocks) = v
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(serde_json::Value::as_array)
                else {
                    continue;
                };
                for block in blocks {
                    if block.get("type").and_then(serde_json::Value::as_str) == Some("tool_use")
                        && let Some(id) = block.get("id").and_then(serde_json::Value::as_str)
                    {
                        ids.push(id.to_owned());
                    }
                }
            }
        }
    }
    ids
}

/// A sub-agent the agent waits on also reports a task that names its Agent
/// call (seen at 2.1.149), which is what lets the activity report show it as
/// that open call rather than as background work. That rests on the call
/// staying open while the sub-agent works: its progress arrives, and none
/// arrives after the call closes. A background launch fails this, since its
/// call returns at once and progress follows. At 2.1.302 (2026-10-19) the
/// task ended one event before its call closed; either order passes, because
/// the report handles both and a flip only shows the sub-agent as background
/// work for the instant between the two. The run prints which.
fn assert_task_names_waited_on_call(events: &[AdapterEvent], agent_call_id: &str) {
    let task = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::TaskStarted {
                task_id,
                tool_use_id,
                ..
            } if tool_use_id.as_deref() == Some(agent_call_id) => Some(task_id.clone()),
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!("no task names the Agent call {agent_call_id}; events: {events:?}")
        });
    let position = |wanted: &dyn Fn(&AdapterEvent) -> bool| events.iter().position(wanted);
    let call_closed = position(&|e| {
        matches!(e, AdapterEvent::ToolCompleted { tool_use_id, .. } if tool_use_id == agent_call_id)
    })
    .expect("the Agent call closes");
    let task_ended =
        position(&|e| matches!(e, AdapterEvent::TaskEnded { task_id, .. } if *task_id == task))
            .unwrap_or_else(|| panic!("task {task} never ended; events: {events:?}"));
    let turn_ended = position(&|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("must observe a terminal TurnEnd");
    assert!(task_ended < turn_ended, "the task ends inside its turn");
    let progress: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(
            |(_, e)| matches!(e, AdapterEvent::TaskProgress { task_id, .. } if *task_id == task),
        )
        .map(|(at, _)| at)
        .collect();
    assert!(
        !progress.is_empty(),
        "the sub-agent ran a shell command but reported no progress; events: {events:?}"
    );
    assert!(
        progress.iter().all(|&at| at < call_closed),
        "progress arrived after the Agent call closed (at event {call_closed}), as for a \
         background launch: progress at events {progress:?}; events: {events:?}"
    );
    eprintln!(
        "foreground sub-agent: progress at events {progress:?}, task ended at event \
         {task_ended}, Agent call closed at event {call_closed} ({})",
        if task_ended < call_closed {
            "task ended first"
        } else {
            "call closed first"
        }
    );
}

/// Probes the `parent_tool_use_id` short-circuit in `parser.rs`: when a
/// Claude turn delegates via the `Agent` tool, the parent stream carries
/// subagent-internal `tool_use` / `tool_result` records tagged with
/// `parent_tool_use_id = <Agent tool_use id>`. Those must be suppressed at
/// the parent turn level so the live transcript collapses to one
/// `ToolStarted{Agent}` + one matching `ToolCompleted` for the delegation
/// — matching what the rehydrated session-file view shows.
///
/// **Assertions are deliberately split.** Claude may legitimately invoke
/// preliminary tools (e.g. `TodoWrite`) at the parent level before
/// delegating; counting all `ToolStarted`s would falsely fail on those
/// runs. But naively allow-listing by name (e.g. "exactly one `Agent`
/// start") would let a *bug-leaked* `Bash` slip through unnoticed, because
/// the leaked call's name is `Bash`, not `Agent`. The check therefore
/// pairs two assertions:
///
/// 1. Exactly one parent-turn `ToolStarted` with `name == "Agent"` plus
///    its matching `ToolCompleted` — that's the delegation contract.
/// 2. No parent-stream `ToolStarted` / `ToolCompleted` carries a
///    `tool_use_id` that appears in any subagent sidecar — that's the
///    bug-detection contract, grounded in real subagent-emitted ids.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_subagent_collapses_to_parent_tool_call() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let adapter = ClaudeCodeAdapter::new();
    let agent = claude_agent();
    let session_id = match &agent.session_locator {
        Some(SessionLocator::Uuid(id)) => *id,
        _ => panic!("Claude agents pre-mint a UUID session locator"),
    };
    let turn_id = Uuid::now_v7();
    let stream = adapter
        .dispatch(
            &agent,
            tmp.path(),
            "Use the Agent tool to launch exactly one general-purpose subagent whose \
             instruction is: run the bash command 'echo hello-from-subagent' and report \
             its exact output. After it returns, reply with the single word done.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let events: Vec<AdapterEvent> = stream.collect().await;

    // Drift guard: passing the assertions below would be vacuous if Claude
    // delegated but the subagent answered without using any internal tools
    // — no tagged tool records would have existed for a bug-present parser
    // to leak. Confirm the subagent sidecar holds at least one tool_use.
    let subagent_tool_use_ids = collect_subagent_tool_use_ids(session_id);
    assert!(
        !subagent_tool_use_ids.is_empty(),
        "subagent didn't run any internal tools (sidecar tool_use count = 0); \
         this run didn't exercise the bug path. The prompt asked for a bash command — Claude may \
         have answered without delegating, or the subagent decided to answer without using its \
         tools. Adjust the prompt to be more explicit, or re-run.",
    );

    // (1) Exactly one parent-turn ToolStarted with name == "Agent", plus
    // its matching ToolCompleted. Tolerates incidental parent-level tools
    // (TodoWrite etc.) — we don't constrain the total count.
    let agent_starts: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::ToolStarted { name, .. } if name == "Agent"))
        .collect();
    assert_eq!(
        agent_starts.len(),
        1,
        "expected exactly one ToolStarted with name=\"Agent\" (the delegation); got {}. Events: {:?}",
        agent_starts.len(),
        events,
    );
    let AdapterEvent::ToolStarted {
        tool_use_id: agent_call_id,
        ..
    } = agent_starts[0]
    else {
        unreachable!();
    };
    let agent_completed = events.iter().find(|e| {
        matches!(
            e,
            AdapterEvent::ToolCompleted { tool_use_id, .. } if tool_use_id == agent_call_id
        )
    });
    assert!(
        agent_completed.is_some(),
        "Agent ToolStarted ({agent_call_id}) had no matching ToolCompleted. Events: {events:?}",
    );

    // (1b) The task this delegation reports names its Agent call.
    assert_task_names_waited_on_call(&events, agent_call_id);

    // (2) No parent-stream ToolStarted/ToolCompleted may carry a tool_use_id
    // that was emitted inside a subagent. A match here is the subagent-leak bug —
    // a subagent-internal call leaking into the parent turn.
    let leaked: Vec<(&str, &str)> = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ToolStarted { tool_use_id, .. } => subagent_tool_use_ids
                .iter()
                .find(|sid| sid.as_str() == tool_use_id)
                .map(|sid| ("ToolStarted", sid.as_str())),
            AdapterEvent::ToolCompleted { tool_use_id, .. } => subagent_tool_use_ids
                .iter()
                .find(|sid| sid.as_str() == tool_use_id)
                .map(|sid| ("ToolCompleted", sid.as_str())),
            _ => None,
        })
        .collect();
    assert!(
        leaked.is_empty(),
        "subagent-internal tool_use_id(s) leaked into the parent stream — the subagent-leak bug. \
         Leaked: {leaked:?}. Subagent ids: {subagent_tool_use_ids:?}. Events: {events:?}",
    );

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("must observe a terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed); got: {terminal:?}"
    );
}
