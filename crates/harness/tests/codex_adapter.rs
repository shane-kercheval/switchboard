//! Integration tests for `CodexAdapter`: drive the adapter end-to-end with
//! the `fake_codex` fixture binary, asserting on the emitted `AdapterEvent`
//! sequences. These run as part of `make test`; live tests against the real
//! `codex` CLI live in `crates/harness/tests/live.rs` (`#[ignore]`-gated).

use std::fmt::Write as _;
use std::path::Path;

use futures::StreamExt;
use switchboard_core::{AgentRecord, HarnessKind, SessionLocator};
use switchboard_harness::{
    AdapterEvent, CodexAdapter, DispatchError, DispatchOptions, FailureKind, HarnessAdapter,
    OwnMcpServer, ToolKind, TurnOutcome,
};
use uuid::Uuid;

#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use tokio_util::sync::CancellationToken;

#[cfg(unix)]
mod common;
#[cfg(unix)]
use common::{assert_group_reaped, wait_for_pgid};

const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_fake_codex");
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex");

fn fixture(name: &str) -> String {
    format!("{FIXTURES}/{name}.jsonl")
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
        name: "test-codex".to_owned(),
        harness: HarnessKind::Codex,
        // A fresh Codex agent has no locator until its first dispatch captures one.
        session_locator: None,
        created_at: chrono::Utc::now(),
    }
}

/// A Codex agent resuming an existing session — its locator is already on the
/// record (as the dispatcher's live-read factory would supply it after a prior
/// capture).
fn codex_agent_resuming(thread_id: &str, partition_date: chrono::NaiveDate) -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        session_locator: Some(SessionLocator::Codex {
            thread_id: thread_id.to_owned(),
            partition_date,
        }),
        ..codex_agent()
    }
}

/// The Codex locator carried by the dispatch's capture event, or `None` if it
/// emitted none (a resume). Asserts at most one capture per dispatch.
fn captured_codex(events: &[AdapterEvent]) -> Option<(String, chrono::NaiveDate)> {
    let mut captures = events.iter().filter_map(|e| match e {
        AdapterEvent::SessionLocatorCaptured {
            locator:
                SessionLocator::Codex {
                    thread_id,
                    partition_date,
                },
        } => Some((thread_id.clone(), *partition_date)),
        _ => None,
    });
    let first = captures.next();
    assert!(
        captures.next().is_none(),
        "a dispatch must emit at most one SessionLocatorCaptured event"
    );
    first
}

fn outcome_of(events: &[AdapterEvent]) -> &TurnOutcome {
    events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::TurnEnd { outcome, .. } => Some(outcome),
            _ => None,
        })
        .expect("a TurnEnd event")
}

/// Dispatch the agent at the `fake_codex` binary with the named fixture as
/// the prompt (which `fake_codex` interprets as the fixture path). Drains
/// the stream to a `Vec<AdapterEvent>` for assertion. Always injects a
/// fresh empty `home_dir` so post-terminal enrichment runs against an
/// empty ~/.codex/sessions (no developer-environment leakage) — and
/// degrades gracefully to default-Enrichment (no derived events).
async fn dispatch_fixture(
    agent: &AgentRecord,
    cwd: &Path,
    fixture_path: &str,
) -> Vec<AdapterEvent> {
    let home = tempfile::TempDir::new().unwrap();
    let turn_id = Uuid::now_v7();
    let adapter = CodexAdapter::with_binary_and_home(FAKE_CODEX, home.path());
    let stream = adapter
        .dispatch(
            agent,
            cwd,
            fixture_path,
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed");
    stream.collect().await
    // `home` drops after the stream is fully collected; the producer task
    // is done by then so no use-after-drop risk.
}

#[tokio::test]
async fn text_only_fixture_yields_chunk_then_completed() {
    let tmp = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();
    let events = dispatch_fixture(&agent, tmp.path(), &fixture("text-only")).await;

    let chunks: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(chunks, vec!["ack"]);

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1);
    assert!(matches!(
        terminals[0],
        AdapterEvent::TurnEnd {
            outcome: TurnOutcome::Completed,
            ..
        }
    ));
}

#[tokio::test]
async fn tool_use_fixture_yields_command_execution_sequence() {
    let tmp = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();
    let events = dispatch_fixture(&agent, tmp.path(), &fixture("tool-use")).await;
    // Expected sequence (from the captured fixture):
    //   ToolStarted(command_execution) → ToolCompleted → ContentChunk → TurnEnd(Completed)
    let tool_started = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::ToolStarted { .. }))
        .expect("ToolStarted expected");
    match tool_started {
        AdapterEvent::ToolStarted {
            kind,
            name,
            tool_use_id,
            ..
        } => {
            assert_eq!(*kind, ToolKind::Builtin);
            assert_eq!(name, "command_execution");
            assert_eq!(tool_use_id, "item_0");
        }
        _ => unreachable!(),
    }

    let tool_completed = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::ToolCompleted { .. }))
        .expect("ToolCompleted expected");
    match tool_completed {
        AdapterEvent::ToolCompleted {
            is_error,
            output,
            tool_use_id,
            ..
        } => {
            assert!(!is_error);
            assert_eq!(tool_use_id, "item_0");
            assert!(output.contains("alpha.txt"));
        }
        _ => unreachable!(),
    }

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AdapterEvent::ContentChunk { .. }))
    );
    assert!(matches!(
        events.last().unwrap(),
        AdapterEvent::TurnEnd {
            outcome: TurnOutcome::Completed,
            ..
        }
    ));
}

#[tokio::test]
async fn mcp_tool_call_fixture_yields_mcp_tool_started_with_server_dot_tool_name() {
    let tmp = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();
    let events = dispatch_fixture(&agent, tmp.path(), &fixture("mcp-tool-call")).await;

    let tool_started = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::ToolStarted { .. }))
        .expect("ToolStarted expected");
    match tool_started {
        AdapterEvent::ToolStarted { kind, name, .. } => {
            assert_eq!(*kind, ToolKind::Mcp);
            assert_eq!(name, "example_mcp_server.list_tags");
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn auth_failure_fixture_yields_auth_failure_terminal() {
    let tmp = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();
    let events = dispatch_fixture(&agent, tmp.path(), &fixture("auth-failure")).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one terminal event");
    match terminals[0] {
        AdapterEvent::TurnEnd {
            outcome: TurnOutcome::Failed { kind, message },
            ..
        } => {
            assert_eq!(*kind, FailureKind::AuthFailure);
            // Authored Codex auth message — raw "401 Unauthorized" replaced
            // with uniform actionable text. End-to-end through the adapter
            // (not just the parser).
            assert!(message.contains("Codex authentication required"));
            assert!(message.contains("codex login"));
            assert!(!message.contains("reload Switchboard"));
        }
        other => panic!("expected TurnEnd(AuthFailure), got {other:?}"),
    }
}

#[tokio::test]
async fn errored_fixture_unwraps_json_encoded_message() {
    let tmp = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();
    let events = dispatch_fixture(&agent, tmp.path(), &fixture("errored")).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1);
    match terminals[0] {
        AdapterEvent::TurnEnd {
            outcome: TurnOutcome::Failed { kind, message },
            ..
        } => {
            assert_eq!(*kind, FailureKind::HarnessError);
            assert!(
                message.contains("invalid-model-name"),
                "expected inner unwrapped message, got: {message}"
            );
        }
        other => panic!("expected TurnEnd(HarnessError) with unwrapped message, got {other:?}"),
    }
}

#[tokio::test]
async fn first_dispatch_emits_captured_locator_with_thread_id() {
    let tmp = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();
    let events = dispatch_fixture(&agent, tmp.path(), &fixture("text-only")).await;

    // The capture event carries the thread_id from the fixture's thread.started;
    // the dispatcher persists it to the registry (no sidecar written here).
    let (thread_id, _date) =
        captured_codex(&events).expect("first dispatch emits a captured Codex locator");
    assert_eq!(thread_id, "00000000-0000-7000-8000-000000000001");

    let sidecar = tmp
        .path()
        .join(".switchboard")
        .join("projects")
        .join(agent.project_id.to_string())
        .join("sessions")
        .join(format!("{}.jsonl", agent.id));
    assert!(
        !sidecar.exists(),
        "the adapter no longer writes a session-link sidecar"
    );
}

#[tokio::test]
async fn first_dispatch_captures_local_date_not_utc() {
    // Pins the date-partition contract: Codex partitions session files by
    // **local** date, so the captured locator stamps
    // `chrono::Local::now().date_naive()` (not `Utc::now()`). For hosts whose
    // local date differs from UTC at capture time (any user west of UTC after
    // ~16:00 local, or east of UTC before ~08:00), a regression to `Utc::now()`
    // surfaces here.
    //
    // **Detection is timezone-conditional.** On hosts where local date equals
    // UTC date (CI at UTC; users at UTC) `Local::now() == Utc::now()` collapses
    // the two paths, and a reverted-to-`Utc::now()` regression would pass this
    // test. Clock-injection is the proper fix; deferred. For now this is a
    // developer-machine drift catcher (where `make test-live` runs anyway).
    //
    // The acceptance window is `[local_before, local_after]` — a dispatch that
    // legitimately straddles local midnight may stamp either date.
    let tmp = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();

    let local_before = chrono::Local::now().date_naive();
    let events = dispatch_fixture(&agent, tmp.path(), &fixture("text-only")).await;
    let local_after = chrono::Local::now().date_naive();

    let (_thread_id, captured_date) =
        captured_codex(&events).expect("first dispatch emits a captured Codex locator");

    assert!(
        captured_date == local_before || captured_date == local_after,
        "partition_date must be the LOCAL date at capture time \
         (one of [{local_before}, {local_after}]), not the UTC date. got {captured_date}",
    );
}

#[tokio::test]
async fn resume_dispatch_reads_record_locator_and_emits_no_capture() {
    // On resume the locator is on the record (no re-capture). The adapter reads
    // it as dispatch input and emits no SessionLocatorCaptured event — so the
    // dispatcher never re-persists, and the partition-date can't be recomputed.
    let tmp = tempfile::TempDir::new().unwrap();
    let date = chrono::NaiveDate::from_ymd_opt(2026, 5, 1).unwrap();
    let agent = codex_agent_resuming("00000000-0000-7000-8000-000000000001", date);

    let events = dispatch_fixture(&agent, tmp.path(), &fixture("text-only")).await;

    assert!(
        matches!(outcome_of(&events), TurnOutcome::Completed),
        "resume turn completes"
    );
    assert!(
        captured_codex(&events).is_none(),
        "a resume (locator already on the record) emits no capture event"
    );
}

#[tokio::test]
async fn truncated_stream_synthesizes_adapter_failure_with_buffered_error() {
    // Build an inline fixture that emits an `error` then drops without
    // turn.failed — adapter must synthesize AdapterFailure including the
    // buffered error message (unwrapped) and the EOF suffix.
    let tmp = tempfile::TempDir::new().unwrap();
    let fixture_path = tmp.path().join("truncated.jsonl");
    std::fs::write(
        &fixture_path,
        r#"{"type":"thread.started","thread_id":"00000000-0000-7000-8000-000000000099"}
{"type":"turn.started"}
{"type":"error","message":"transient downstream failure"}
"#,
    )
    .unwrap();

    let agent = codex_agent();
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let turn_id = Uuid::now_v7();
    let stream = CodexAdapter::with_binary_and_home(FAKE_CODEX, home.path())
        .dispatch(
            &agent,
            cwd.path(),
            fixture_path.to_str().unwrap(),
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one terminal event");
    match terminals[0] {
        AdapterEvent::TurnEnd {
            outcome:
                TurnOutcome::Failed {
                    kind: FailureKind::AdapterFailure,
                    message,
                },
            ..
        } => {
            assert!(
                message.contains("transient downstream failure"),
                "buffered error must surface: {message}"
            );
            assert!(
                message.contains("stream ended without turn.failed"),
                "EOF marker must appear: {message}"
            );
        }
        other => panic!("expected TurnEnd(AdapterFailure), got {other:?}"),
    }
}

#[tokio::test]
async fn a_fork_whose_parent_file_is_gone_fails_its_turn_with_codexs_error() {
    // What the missing-parent probe saw when it resumed a fork whose parent
    // rollout had been deleted (harness-behavior §3.5): exit 1, no stdout
    // events at all, and this one stderr line, verbatim. This proves the
    // adapter turns that shape into the failed turn Switchboard shows; the
    // probe itself ran Codex directly, not through Switchboard.
    const CODEX_ERROR: &str = "Error: thread/resume: thread/resume failed: invalid paginated history lineage for 01a12d13-1b40-7232-8895-631605068ea7: missing source rollout (code -32600)";
    let tmp = tempfile::TempDir::new().unwrap();
    let fixture_path = tmp.path().join("missing-parent.jsonl");
    std::fs::write(
        &fixture_path,
        format!("// stderr:{CODEX_ERROR}\n// exit:1\n"),
    )
    .unwrap();
    let agent = codex_agent_resuming(
        "01a12d13-2870-7f61-93dc-f2b7256018a6",
        chrono::NaiveDate::from_ymd_opt(2026, 10, 11).unwrap(),
    );
    let home = tempfile::TempDir::new().unwrap();

    let events: Vec<AdapterEvent> = CodexAdapter::with_binary_and_home(FAKE_CODEX, home.path())
        .dispatch(
            &agent,
            tmp.path(),
            fixture_path.to_str().unwrap(),
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed")
        .collect()
        .await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one terminal event: {events:?}");
    match terminals[0] {
        AdapterEvent::TurnEnd {
            outcome:
                TurnOutcome::Failed {
                    kind: FailureKind::AdapterFailure,
                    message,
                },
            ..
        } => {
            assert!(
                message.starts_with("harness exited without terminal stream event; stderr: "),
                "got {message}"
            );
            assert!(message.contains(CODEX_ERROR), "got {message}");
        }
        other => panic!("expected TurnEnd(AdapterFailure), got {other:?}"),
    }
}

/// The line `codex exec` 0.176.0+ prints to stderr when it exits before
/// starting a session because no login is available.
const CODEX_SIGNED_OUT_LINE: &str = "Error: Not logged in. Run `codex login` or set CODEX_API_KEY.";

#[tokio::test]
async fn a_signed_out_exit_fails_as_auth_failure() {
    // The shape codex-cli 0.177.3 produced with no login: exit 1, nothing on
    // stdout, and the signed-out line on stderr.
    let tmp = tempfile::TempDir::new().unwrap();
    let fixture_path = tmp.path().join("signed-out.jsonl");
    std::fs::write(
        &fixture_path,
        format!("// stderr_raw:Reading additional input from stdin...\n// stderr_raw:{CODEX_SIGNED_OUT_LINE}\n// exit:1\n"),
    )
    .unwrap();

    let events = dispatch_fixture(&codex_agent(), tmp.path(), fixture_path.to_str().unwrap()).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one terminal event: {events:?}");
    match terminals[0] {
        AdapterEvent::TurnEnd {
            outcome: TurnOutcome::Failed { kind, message },
            ..
        } => {
            assert_eq!(*kind, FailureKind::AuthFailure, "got {message}");
            assert!(
                message.contains("Codex authentication required"),
                "got {message}"
            );
            assert!(message.contains("codex login"), "got {message}");
        }
        other => panic!("expected TurnEnd(AuthFailure), got {other:?}"),
    }
}

#[tokio::test]
async fn a_config_error_quoting_the_signed_out_sentence_stays_an_adapter_failure() {
    // Codex's config errors quote the offending config.toml line as
    // `<n> | <line>` and exit 1 (config/src/diagnostics.rs at rust-v0.177.3).
    let quoted = format!("3 | note = \"{CODEX_SIGNED_OUT_LINE}\"");
    let tmp = tempfile::TempDir::new().unwrap();
    let fixture_path = tmp.path().join("quoted-config-line.jsonl");
    std::fs::write(
        &fixture_path,
        format!("// stderr_raw:/home/me/.codex/config.toml:3:8: invalid type\n// stderr_raw:  |\n// stderr_raw:{quoted}\n// exit:1\n"),
    )
    .unwrap();

    let events = dispatch_fixture(&codex_agent(), tmp.path(), fixture_path.to_str().unwrap()).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one terminal event: {events:?}");
    match terminals[0] {
        AdapterEvent::TurnEnd {
            outcome:
                TurnOutcome::Failed {
                    kind: FailureKind::AdapterFailure,
                    message,
                },
            ..
        } => assert!(message.contains(&quoted), "got {message}"),
        other => panic!("expected TurnEnd(AdapterFailure), got {other:?}"),
    }
}

#[tokio::test]
async fn a_completed_turn_keeps_its_outcome_when_stderr_has_the_signed_out_line() {
    // The signed-out line counts only when no terminal stream event arrived.
    let tmp = tempfile::TempDir::new().unwrap();
    let fixture_path = tmp.path().join("completed-with-line.jsonl");
    let turn = std::fs::read_to_string(fixture("text-only")).unwrap();
    std::fs::write(
        &fixture_path,
        format!("// stderr_raw:{CODEX_SIGNED_OUT_LINE}\n{turn}"),
    )
    .unwrap();

    let events = dispatch_fixture(&codex_agent(), tmp.path(), fixture_path.to_str().unwrap()).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one terminal event: {events:?}");
    assert!(
        matches!(
            terminals[0],
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed), got {:?}",
        terminals[0]
    );
}

#[tokio::test]
async fn corrupt_thread_started_emits_adapter_failure() {
    // thread.started without a thread_id field — the locator can't be
    // captured, so the adapter must fail-loud rather than silently produce
    // an unresumable agent.
    let tmp = tempfile::TempDir::new().unwrap();
    let fixture_path = tmp.path().join("corrupt-thread.jsonl");
    std::fs::write(
        &fixture_path,
        r#"{"type":"thread.started"}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"ack"}}
{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}
"#,
    )
    .unwrap();

    let agent = codex_agent();
    // Bounded: the stream must close promptly after the producer force-kills
    // the child. A regression that omitted the kill would leave the producer
    // task awaiting child.wait() forever (fake_codex sleeps via stderr
    // drain) and the test would hang past this timeout. 5s is generous;
    // healthy path closes in well under 100ms.
    let events = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        dispatch_fixture(&agent, tmp.path(), fixture_path.to_str().unwrap()),
    )
    .await
    .expect("stream must close promptly after corrupt thread.started");

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(
        terminals.len(),
        1,
        "exactly one terminal event from the corrupt-thread.started path"
    );
    match terminals[0] {
        AdapterEvent::TurnEnd {
            outcome:
                TurnOutcome::Failed {
                    kind: FailureKind::AdapterFailure,
                    message,
                },
            ..
        } => {
            assert!(
                message.contains("thread.started") && message.contains("thread_id"),
                "expected corrupt-thread-id explanation, got: {message}"
            );
        }
        other => panic!("expected TurnEnd(AdapterFailure), got {other:?}"),
    }

    // No locator captured — we refused to emit one without a valid thread_id,
    // so the registry stays empty and the next dispatch correctly sees no
    // prior session.
    assert!(
        captured_codex(&events).is_none(),
        "no locator must be captured when thread_id is invalid"
    );
}

#[tokio::test]
async fn first_dispatch_completing_without_thread_started_fails_loud() {
    // A first dispatch that *completes* but never emitted thread.started would
    // capture no locator — the next dispatch would start a fresh session and
    // silently lose context. The adapter must fail the turn loudly instead,
    // mirroring the corrupt-thread.started guard.
    let tmp = tempfile::TempDir::new().unwrap();
    let fixture_path = tmp.path().join("no-thread-started.jsonl");
    std::fs::write(
        &fixture_path,
        r#"{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"ack"}}
{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}
"#,
    )
    .unwrap();

    let agent = codex_agent();
    let events = dispatch_fixture(&agent, tmp.path(), fixture_path.to_str().unwrap()).await;

    match outcome_of(&events) {
        TurnOutcome::Failed {
            kind: FailureKind::AdapterFailure,
            message,
        } => assert!(
            message.contains("thread.started"),
            "expected a no-capture explanation, got: {message}"
        ),
        other => panic!("expected AdapterFailure, got {other:?}"),
    }
    assert!(
        !events.iter().any(|e| matches!(
            e,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )),
        "the turn must not also complete"
    );
    assert!(
        captured_codex(&events).is_none(),
        "no locator is captured when thread.started never arrives"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn malformed_json_mid_stream_force_kills_and_emits_adapter_failure() {
    // The ParseOutcome::Error branch in run_producer's main loop sets
    // force_kill_child and breaks. This test exercises that path with a
    // two-process tree (via the spawn_child_holding_stderr directive),
    // proving both that (a) malformed mid-stream JSON terminates the
    // stream promptly and (b) the kill reaches the descendant — without
    // killpg, the forked child would keep stderr open and the producer
    // would hang past the 5s budget.
    let tmp = tempfile::TempDir::new().unwrap();
    let fixture_path = tmp.path().join("malformed-mid-stream.jsonl");
    std::fs::write(
        &fixture_path,
        r#"// spawn_child_holding_stderr
{"type":"thread.started","thread_id":"00000000-0000-7000-8000-0000000000bb"}
this is not valid json mid-stream
"#,
    )
    .unwrap();

    let agent = codex_agent();
    let events = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        dispatch_fixture(&agent, tmp.path(), fixture_path.to_str().unwrap()),
    )
    .await
    .expect("stream must close promptly after malformed JSON triggers force-kill");

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(
        terminals.len(),
        1,
        "exactly one terminal event from the malformed-JSON path"
    );
    match terminals[0] {
        AdapterEvent::TurnEnd {
            outcome:
                TurnOutcome::Failed {
                    kind: FailureKind::AdapterFailure,
                    message,
                },
            ..
        } => {
            assert!(
                message.contains("malformed JSON"),
                "expected 'malformed JSON' in error message, got: {message}"
            );
        }
        other => panic!("expected TurnEnd(AdapterFailure), got: {other:?}"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn force_kill_signals_whole_process_group_not_just_parent() {
    // Codex's CLI is a two-process tree: a Node parent that spawns a Rust
    // child holding the actual model work. The Rust child inherits stdout
    // / stderr pipes from the parent. If the producer's force_kill_child
    // path used plain `child.kill()` (which signals only the parent PID),
    // the Rust child would keep stderr open and the producer's
    // stderr_task.await would hang on EOF that never arrives.
    //
    // This fixture uses fake_codex's `// spawn_child_holding_stderr`
    // directive to fork a child that inherits stderr and sleeps forever.
    // Then emits a corrupt thread.started to trigger force_kill_child.
    // With killpg (the correct fix), both processes die and the stream
    // closes in milliseconds. With plain kill, this hangs past the 5s
    // timeout.
    let tmp = tempfile::TempDir::new().unwrap();
    let fixture_path = tmp.path().join("two-process-corrupt.jsonl");
    std::fs::write(
        &fixture_path,
        r#"// spawn_child_holding_stderr
{"type":"thread.started"}
"#,
    )
    .unwrap();

    let agent = codex_agent();
    let events = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        dispatch_fixture(&agent, tmp.path(), fixture_path.to_str().unwrap()),
    )
    .await
    .expect("stream must close promptly — killpg must signal the forked child too");

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(
        terminals.len(),
        1,
        "exactly one terminal event from the corrupt-thread.started path"
    );
    assert!(
        matches!(
            terminals[0],
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Failed {
                    kind: FailureKind::AdapterFailure,
                    ..
                },
                ..
            }
        ),
        "expected TurnEnd(AdapterFailure), got: {:?}",
        terminals[0]
    );
}

// --- Post-terminal enrichment ---
//
// These tests stage a temp `home_dir` (via `CodexAdapter::with_binary_and_home`)
// and pre-write a Codex session file at the path the adapter will look up via
// the agent's Codex locator (`thread_id` + `partition_date`). The fixture's
// hardcoded thread_id (`00000000-0000-7000-8000-000000000001`) is what
// `fake_codex` echoes back via the `thread.started` stream event, so on a first
// dispatch the captured thread_id is predictable; resume tests supply the same
// id via `codex_agent_resuming`.

const FIXTURE_THREAD_ID: &str = "00000000-0000-7000-8000-000000000001";

/// The session-file content used by the enrichment tests below. Pinned
/// inline rather than reading the `rate-limits.session.jsonl` fixture
/// directly because the tests assert specific numeric values; coupling the
/// test to the fixture would make a future fixture refresh silently break
/// the assertions.
const ENRICHMENT_SESSION_CONTENT: &str = r#"{"timestamp":"2026-01-01T00:00:00.000Z","type":"session_meta","payload":{"cli_version":"0.130.0","base_instructions":{"text":"long system prompt"}}}
{"timestamp":"2026-01-01T00:00:00.500Z","type":"turn_context","payload":{"model":"gpt-5.5","cwd":"/example/cwd"}}
{"timestamp":"2026-01-01T00:00:01.000Z","type":"event_msg","payload":{"type":"task_started","model_context_window":258400}}
{"timestamp":"2026-01-01T00:00:01.500Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"primary":{"used_percent":42.0,"window_minutes":300}}}}
"#;

fn session_file_path(home: &Path, date: chrono::NaiveDate, session_id: &str) -> std::path::PathBuf {
    // Mirrors the layout `session_file::session_directory` computes in
    // production: `<home>/.codex/sessions/<YYYY>/<MM>/<DD>/rollout-*-<uuid>.jsonl`.
    home.join(".codex")
        .join("sessions")
        .join(date.format("%Y").to_string())
        .join(date.format("%m").to_string())
        .join(date.format("%d").to_string())
        .join(format!("rollout-1747000000000-{session_id}.jsonl"))
}

fn stage_session_file(
    home: &Path,
    date: chrono::NaiveDate,
    session_id: &str,
    content: &str,
) -> std::path::PathBuf {
    let path = session_file_path(home, date, session_id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    path
}

async fn dispatch_with_home(
    agent: &AgentRecord,
    cwd: &Path,
    home: &Path,
    fixture_path: &str,
) -> Vec<AdapterEvent> {
    dispatch_with_home_and_options(agent, cwd, home, fixture_path, DispatchOptions::default()).await
}

async fn dispatch_with_home_and_options(
    agent: &AgentRecord,
    cwd: &Path,
    home: &Path,
    fixture_path: &str,
    options: DispatchOptions,
) -> Vec<AdapterEvent> {
    let turn_id = Uuid::now_v7();
    let adapter = CodexAdapter::with_binary_and_home(FAKE_CODEX, home);
    let stream = adapter
        .dispatch(agent, cwd, fixture_path, turn_id, options)
        .await
        .expect("dispatch should succeed");
    stream.collect().await
}

#[tokio::test]
async fn first_turn_emits_enriched_turn_end_and_session_meta_but_no_rate_limit() {
    // First-turn dispatch with a real session file staged at today's date
    // partition + MCP config + a skill. Asserts the full enriched event
    // sequence: TurnEnd(enriched) → RateLimitEvent → SessionMeta.
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();

    // Stage session file at today's local date (first-turn case — the
    // adapter's `try_persist_sidecar` captures `chrono::Local::now().date_naive()`
    // for `session_partition_date` because Codex partitions session files
    // by local date, not UTC).
    let today = chrono::Local::now().date_naive();
    stage_session_file(
        home.path(),
        today,
        FIXTURE_THREAD_ID,
        ENRICHMENT_SESSION_CONTENT,
    );

    // Stage an MCP config at user scope.
    let config_dir = home.path().join(".codex");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        r#"
[mcp_servers.user_alpha]
command = "x"
"#,
    )
    .unwrap();

    // Stage a skill at user scope.
    let skill_dir = home
        .path()
        .join(".agents")
        .join("skills")
        .join("user_skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# skill").unwrap();

    let events = dispatch_with_home(&agent, cwd.path(), home.path(), &fixture("text-only")).await;

    // Locate the TurnEnd and SessionMeta — and verify ordering.
    let terminal_idx = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("TurnEnd present");
    let session_meta_idx = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::SessionMeta { .. }))
        .expect("SessionMeta emitted on first turn");
    assert!(
        terminal_idx < session_meta_idx,
        "order must be TurnEnd → SessionMeta; got indices {terminal_idx}, {session_meta_idx}"
    );
    // **No rate-limit event, and this is the assertion that keeps it gone.** The
    // rollout still carries `token_count.rate_limits`; reading it produced one
    // unnamed bucket that could not say which quota it described, so quotas are
    // asked for over the app-server protocol instead and that read is not an
    // adapter event.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::RateLimitEvent { .. })),
        "Codex must emit no rate-limit event from its rollout"
    );

    // Enriched context_window from task_started.model_context_window.
    match &events[terminal_idx] {
        AdapterEvent::TurnEnd { usage: Some(u), .. } => {
            assert_eq!(
                u.context_window,
                Some(258_400),
                "context_window enriched from session file"
            );
        }
        other => panic!("expected TurnEnd with Some(usage), got {other:?}"),
    }

    assert_first_turn_session_meta(&events[session_meta_idx]);
}

/// The `SessionMeta` a first enriched turn must carry: model and version off
/// the rollout, the loader-merged registries, and `base_instructions.text`
/// stripped out of `raw`.
fn assert_first_turn_session_meta(event: &AdapterEvent) {
    let AdapterEvent::SessionMeta {
        model,
        harness_version,
        inventory,
        raw,
        ..
    } = event
    else {
        panic!("expected SessionMeta, got {event:?}");
    };
    assert_eq!(model, "gpt-5.5");
    assert_eq!(harness_version, "0.130.0");
    assert!(
        inventory.tools.is_none(),
        "the reader reports no tools for Codex; absent, not empty"
    );
    let mcp_servers = inventory
        .mcp_servers
        .as_ref()
        .expect("MCP servers come from the config loader");
    assert!(
        mcp_servers.iter().any(|s| s.name == "user_alpha"),
        "merged MCP servers must include user_alpha"
    );
    let skill_names: Vec<&str> = inventory
        .skills
        .as_ref()
        .expect("skills present")
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(skill_names, vec!["user_skill"]);
    // base_instructions.text must be stripped to keep IPC payloads small.
    assert_eq!(
        raw.pointer("/payload/base_instructions/text"),
        Some(&serde_json::Value::String(
            "<stripped — see codex-cli-observed.md>".to_owned()
        )),
        "base_instructions.text must be stripped in raw"
    );
}

#[tokio::test]
async fn resume_turn_emits_session_meta_and_enriches_but_no_rate_limit() {
    // A resuming agent carries its locator on the record, so the adapter treats
    // this as a resume — and must still emit `SessionMeta`. The inventory in
    // the rollout changes between turns (a skill installed, a command
    // approved, the sandbox widened), so a once-per-session emission would
    // leave the card describing the agent as it was on its first turn. There
    // used to be a first-turn gate here; re-emitting has no side effects (the
    // reducer replaces the record, and both registries re-read from disk).
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let today = chrono::Utc::now().date_naive();
    let agent = codex_agent_resuming(FIXTURE_THREAD_ID, today);
    stage_session_file(
        home.path(),
        today,
        FIXTURE_THREAD_ID,
        ENRICHMENT_SESSION_CONTENT,
    );

    let events = dispatch_with_home(&agent, cwd.path(), home.path(), &fixture("text-only")).await;

    let terminal_idx = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("TurnEnd present");
    let session_meta_idx = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::SessionMeta { .. }))
        .expect("SessionMeta must fire on a resume turn, not only the first");
    assert!(
        terminal_idx < session_meta_idx,
        "SessionMeta must follow TurnEnd; got indices {terminal_idx}, {session_meta_idx}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::RateLimitEvent { .. })),
        "Codex must emit no rate-limit event from its rollout, on a resume turn either"
    );
    // TurnEnd is still enriched.
    let enriched_window = events.iter().find_map(|e| match e {
        AdapterEvent::TurnEnd { usage: Some(u), .. } => Some(u.context_window),
        _ => None,
    });
    assert_eq!(
        enriched_window,
        Some(Some(258_400)),
        "context_window enriched on resume turns too"
    );
}

/// A rollout whose `world_state` reports the given skills and approved
/// commands, so a test can change the inventory between turns the way
/// installing a skill or approving a command would.
///
/// Built with `json!` rather than a raw string: the `host_skills` body is
/// markdown whose `"### ` sequences terminate every practical raw-string
/// delimiter.
fn world_state_content(skill_lines: &[&str], commands: &serde_json::Value) -> String {
    let body = format!(
        "### Skill roots\n- `r0` = `/root`\n### Available skills\n{}\n",
        skill_lines.join("\n")
    );
    let records = [
        serde_json::json!({
            "timestamp": "2026-01-01T00:00:00.000Z",
            "type": "session_meta",
            "payload": {"cli_version": "0.154.0", "base_instructions": {"text": "long system prompt"}},
        }),
        serde_json::json!({
            "timestamp": "2026-01-01T00:00:00.500Z",
            "type": "turn_context",
            "payload": {"model": "gpt-5.6-terra", "cwd": "/example/cwd", "approval_policy": "never"},
        }),
        serde_json::json!({
            "timestamp": "2026-01-01T00:00:00.700Z",
            "type": "world_state",
            "payload": {"full": true, "state": {
                "host_skills": {"body": body},
                "permissions": {"approved_command_prefixes": commands},
            }},
        }),
        serde_json::json!({
            "timestamp": "2026-01-01T00:00:01.000Z",
            "type": "event_msg",
            "payload": {"type": "task_started", "model_context_window": 258_400},
        }),
    ];
    let mut out = String::new();
    for record in &records {
        writeln!(out, "{record}").expect("writing to a String cannot fail");
    }
    out
}

/// The inventory off the first `SessionMeta` in an event stream.
fn session_meta_inventory(events: &[AdapterEvent]) -> switchboard_harness::SessionInventory {
    events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::SessionMeta { inventory, .. } => Some(inventory.clone()),
            _ => None,
        })
        .expect("SessionMeta emitted")
}

#[tokio::test]
async fn a_second_turn_reports_an_inventory_that_changed_between_turns() {
    // The reason the first-turn gate had to go: a skill installed or a
    // command approved mid-session must reach the card. A fixture cannot see
    // the gate itself — only two dispatches against one session can.
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let today = chrono::Utc::now().date_naive();
    let agent = codex_agent_resuming(FIXTURE_THREAD_ID, today);

    stage_session_file(
        home.path(),
        today,
        FIXTURE_THREAD_ID,
        &world_state_content(
            &["- alpha: First skill. (file: r0/alpha/SKILL.md)"],
            &serde_json::json!([["ls"]]),
        ),
    );
    let first = dispatch_with_home(&agent, cwd.path(), home.path(), &fixture("text-only")).await;
    let before = session_meta_inventory(&first);
    assert_eq!(
        before
            .skills
            .as_deref()
            .expect("skills present")
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha"]
    );
    assert_eq!(before.approved_commands, Some(vec!["ls".to_owned()]));

    // The user installs a skill and approves a command; Codex rewrites its
    // rollout's `world_state`.
    stage_session_file(
        home.path(),
        today,
        FIXTURE_THREAD_ID,
        &world_state_content(
            &[
                "- alpha: First skill. (file: r0/alpha/SKILL.md)",
                "- beta: Newly installed. (file: r0/beta/SKILL.md)",
            ],
            &serde_json::json!([["ls"], ["git", "push"]]),
        ),
    );
    let second = dispatch_with_home(&agent, cwd.path(), home.path(), &fixture("text-only")).await;
    let after = session_meta_inventory(&second);
    assert_eq!(
        after
            .skills
            .as_deref()
            .expect("skills present")
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha", "beta"],
        "the second turn must carry the newly installed skill"
    );
    assert_eq!(
        after.approved_commands,
        Some(vec!["ls".to_owned(), "git push".to_owned()]),
        "the second turn must carry the newly approved command"
    );
}

#[tokio::test]
async fn attach_flow_first_dispatch_emits_session_meta_despite_locator_present() {
    // An attached agent already has its locator on the record (mimicking the
    // attach-existing-session flow), which the old first-turn gate read as a
    // resume — leaving an attached Codex agent's card empty until some other
    // path fired. `is_first_dispatch_after_attach` existed to override that.
    //
    // Now that every turn emits `SessionMeta`, the attach dispatch is covered
    // without the override. This test is kept as the regression guard for the
    // case the flag was introduced for: an attached agent's first dispatch
    // must populate the card, however that is achieved.
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let today = chrono::Utc::now().date_naive();
    // Locator present at dispatch start — without the override this would
    // suppress SessionMeta.
    let agent = codex_agent_resuming(FIXTURE_THREAD_ID, today);
    stage_session_file(
        home.path(),
        today,
        FIXTURE_THREAD_ID,
        ENRICHMENT_SESSION_CONTENT,
    );

    let options = DispatchOptions {
        is_first_dispatch_after_attach: true,
        ..Default::default()
    };
    let events = dispatch_with_home_and_options(
        &agent,
        cwd.path(),
        home.path(),
        &fixture("text-only"),
        options,
    )
    .await;

    let session_meta = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::SessionMeta { .. }));
    assert!(
        session_meta.is_some(),
        "an attached agent's first dispatch must emit SessionMeta; got events: {events:#?}"
    );
}

#[tokio::test]
async fn cross_midnight_uses_record_date_not_today() {
    // The record's partition_date says yesterday; host clock says today.
    // Enrichment must use the record's date, not recompute it.
    //
    // We can't move the host clock backwards, so we stage the file at
    // "yesterday" relative to Utc::now(). The adapter, on this resume dispatch,
    // must read the locator's date (yesterday) and find the file — not call
    // Utc::today() and look in today's empty directory.
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let yesterday = chrono::Utc::now().date_naive() - chrono::Duration::days(1);
    let agent = codex_agent_resuming(FIXTURE_THREAD_ID, yesterday);
    stage_session_file(
        home.path(),
        yesterday,
        FIXTURE_THREAD_ID,
        ENRICHMENT_SESSION_CONTENT,
    );

    let events = dispatch_with_home(&agent, cwd.path(), home.path(), &fixture("text-only")).await;

    let enriched_window = events.iter().find_map(|e| match e {
        AdapterEvent::TurnEnd { usage: Some(u), .. } => Some(u.context_window),
        _ => None,
    });
    assert_eq!(
        enriched_window,
        Some(Some(258_400)),
        "enrichment must use the record's partition_date (yesterday), not today"
    );
    // The enriched window above is the proof of traversal: it can only come from
    // yesterday's file. There is no longer a rate-limit event to corroborate it —
    // Codex's quotas come from the account read, not the rollout.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::RateLimitEvent { .. })),
        "Codex must emit no rate-limit event from its rollout"
    );
}

#[tokio::test]
async fn enrichment_replaces_cumulative_stream_usage_with_per_turn_usage() {
    // The stream's `turn.completed.usage` carries thread-cumulative totals
    // (codex-rs fills it from `total_token_usage`, restored from the rollout
    // on resume) — on a long session it reads several times the context
    // window. The session file's `token_count.info.last_token_usage` is the
    // real per-turn usage; the post-terminal enrichment must replace the
    // stream numbers with it, or the context bar renders >100%.
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();

    let session_content = r#"{"timestamp":"2026-01-01T00:00:00.000Z","type":"session_meta","payload":{"cli_version":"0.130.0"}}
{"timestamp":"2026-01-01T00:00:01.000Z","type":"event_msg","payload":{"type":"task_started","model_context_window":258400}}
{"timestamp":"2026-01-01T00:00:02.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":2555875,"cached_input_tokens":2151040,"output_tokens":18095,"reasoning_output_tokens":8409},"last_token_usage":{"input_tokens":144276,"cached_input_tokens":141184,"output_tokens":723,"reasoning_output_tokens":298}},"rate_limits":null}}
"#;
    let today = chrono::Local::now().date_naive();
    stage_session_file(home.path(), today, FIXTURE_THREAD_ID, session_content);

    let events = dispatch_with_home(&agent, cwd.path(), home.path(), &fixture("text-only")).await;

    let usage = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::TurnEnd { usage: Some(u), .. } => Some(u.clone()),
            _ => None,
        })
        .expect("TurnEnd with usage");
    // Per-turn values from last_token_usage — not the stream fixture's
    // numbers (input 15568 / output 5) and not the cumulative totals.
    assert_eq!(usage.input_tokens, 144_276);
    assert_eq!(usage.output_tokens, 723);
    assert_eq!(usage.cached_input_tokens, Some(141_184));
    assert_eq!(usage.reasoning_output_tokens, Some(298));
    assert_eq!(
        usage.context_input_tokens,
        Some(144_276),
        "occupancy from the final request's input side"
    );
    assert_eq!(
        usage.context_window,
        Some(258_400),
        "window overlay still applies on top of the per-turn usage"
    );
}

#[tokio::test]
async fn missing_session_file_emits_unenriched_turn_end_and_no_derived_events() {
    // No staged session file at all → load_with_retry returns
    // Enrichment::default() → TurnEnd has usage with context_window: None,
    // no RateLimitEvent, no SessionMeta (cli_version + model both absent →
    // build_session_meta_fields returns None).
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();

    let events = dispatch_with_home(&agent, cwd.path(), home.path(), &fixture("text-only")).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one TurnEnd");
    match terminals[0] {
        AdapterEvent::TurnEnd {
            usage: Some(u),
            outcome: TurnOutcome::Completed,
            ..
        } => {
            // Stream-derived usage is present; context_window is None
            // because enrichment found nothing.
            assert!(
                u.context_window.is_none(),
                "no session file → context_window stays None"
            );
            // The stream's counts are thread-cumulative, so without
            // enrichment there is no occupancy value — the context bar
            // hides rather than rendering the inflated number.
            assert!(
                u.context_input_tokens.is_none(),
                "no session file → context_input_tokens stays None"
            );
        }
        other => panic!("expected TurnEnd(Completed) with Some(usage), got {other:?}"),
    }
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::RateLimitEvent { .. })),
        "no rate_limits found → no RateLimitEvent"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::SessionMeta { .. })),
        "no model/cli_version found → no SessionMeta"
    );
}

#[tokio::test]
async fn project_scope_mcp_config_overlays_user_scope() {
    // Project-scope <cwd>/.codex/config.toml entries appear alongside
    // user-scope entries in the SessionMeta.mcp_servers list.
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let agent = codex_agent();
    // First-turn case: adapter writes sidecar with `Local::now()`. Stage
    // the session file at the same local date.
    let today = chrono::Local::now().date_naive();
    stage_session_file(
        home.path(),
        today,
        FIXTURE_THREAD_ID,
        ENRICHMENT_SESSION_CONTENT,
    );

    let user_config_dir = home.path().join(".codex");
    std::fs::create_dir_all(&user_config_dir).unwrap();
    std::fs::write(
        user_config_dir.join("config.toml"),
        r#"
[mcp_servers.from_user]
command = "u"
"#,
    )
    .unwrap();

    let project_config_dir = cwd.path().join(".codex");
    std::fs::create_dir_all(&project_config_dir).unwrap();
    std::fs::write(
        project_config_dir.join("config.toml"),
        r#"
[mcp_servers.from_project]
command = "p"
"#,
    )
    .unwrap();

    let events = dispatch_with_home(&agent, cwd.path(), home.path(), &fixture("text-only")).await;

    let session_meta = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::SessionMeta { inventory, .. } => inventory.mcp_servers.clone(),
            _ => None,
        })
        .expect("SessionMeta emitted on first turn");
    let names: Vec<&str> = session_meta.iter().map(|s| s.name.as_str()).collect();
    assert!(
        names.contains(&"from_user") && names.contains(&"from_project"),
        "merged registry must include both scopes; got {names:?}"
    );
    assert!(
        session_meta.iter().all(|s| s.status == "configured"),
        "all entries report status='configured'"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_kills_whole_group_and_emits_no_terminal() {
    // Codex is the load-bearing cancel case: it exits 0 on SIGTERM, emits no
    // terminal event, and runs a two-process tree. The fixture spawns a child
    // that holds the stderr pipe open, then `// hang`s. On cancel the adapter
    // must `killpg` the WHOLE group (not just the parent) — otherwise the
    // spawned child keeps stderr open and the stderr-drain `.await` hangs,
    // tripping this test's timeout. And the adapter must emit no terminal
    // (the dispatcher synthesizes `Cancelled`).
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let pgid_path = cwd.path().join("child.pgid");
    let fixture_path = cwd.path().join("cancel-fixture.jsonl");
    let body = format!(
        "// pgid_to:{}\n// spawn_child_holding_stderr\n// hang\n",
        pgid_path.display()
    );
    std::fs::write(&fixture_path, body).unwrap();

    let adapter = CodexAdapter::with_binary_and_home(FAKE_CODEX, home.path());
    let token = CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let stream = adapter
        .dispatch(
            &codex_agent(),
            cwd.path(),
            fixture_path.to_str().unwrap(),
            Uuid::now_v7(),
            options,
        )
        .await
        .expect("dispatch should succeed");

    let leader = wait_for_pgid(&pgid_path).await;
    token.cancel();

    let events: Vec<AdapterEvent> = tokio::time::timeout(Duration::from_secs(15), stream.collect())
        .await
        .expect("stream must end promptly after cancel (no stderr-pipe hang), not time out");

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnEnd { .. })),
        "adapter must emit no terminal event on cancel; got: {events:?}"
    );
    assert_group_reaped(leader).await;
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_recovers_turn_identity_from_session_file() {
    // The cancel path's identity recovery: Codex never surfaces its durable
    // per-turn id in the exec stream, and cancellation skips the post-terminal
    // enrichment that normally reads it — so after killing the group, the
    // adapter reads the (now-stable) rollout file itself and surfaces
    // `turn_context.turn_id` as `TurnIdentity`. The dispatcher journals the
    // cancelled turn's `TurnLink` from it; without this, every cancelled turn
    // permanently lacks a link. Still no terminal event (the dispatcher
    // synthesizes `Cancelled`).
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let thread_id = "00000000-0000-7000-8000-0000000000cd";
    let fixture_path = cwd.path().join("cancel-identity-fixture.jsonl");
    std::fs::write(
        &fixture_path,
        format!("{{\"type\":\"thread.started\",\"thread_id\":\"{thread_id}\"}}\n// hang\n"),
    )
    .unwrap();
    let adapter = CodexAdapter::with_binary_and_home(FAKE_CODEX, home.path());
    let token = CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let mut stream = adapter
        .dispatch(
            &codex_agent(),
            cwd.path(),
            fixture_path.to_str().unwrap(),
            Uuid::now_v7(),
            options,
        )
        .await
        .expect("dispatch should succeed");

    // Consume until the locator capture proves the adapter read
    // `thread.started` — only then does cancel exercise the recovery (an
    // earlier cancel races the capture and legitimately yields no identity).
    let mut events: Vec<AdapterEvent> = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(15), stream.next())
            .await
            .expect("locator capture must arrive before the timeout")
            .expect("stream must not end before the locator capture");
        let is_capture = matches!(ev, AdapterEvent::SessionLocatorCaptured { .. });
        events.push(ev);
        if is_capture {
            break;
        }
    }
    // Stage the rollout only NOW — after dispatch, as in reality (Codex writes
    // the file after our spawn). The freshness guard compares the tail turn's
    // `task_started` timestamp against a pre-spawn anchor, so a file staged
    // before dispatch (or with fixed past timestamps) is correctly rejected as
    // a stale predecessor — the negative tests below pin exactly that.
    let now = chrono::Utc::now();
    let date = chrono::Local::now().date_naive();
    stage_session_file(
        home.path(),
        date,
        thread_id,
        &format!(
            "{{\"timestamp\":\"{ts}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"model_context_window\":258400}}}}\n\
             {{\"timestamp\":\"{ts}\",\"type\":\"turn_context\",\"payload\":{{\"turn_id\":\"key-cancelled-turn\",\"model\":\"gpt-5.5\"}}}}\n",
            ts = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        ),
    );
    token.cancel();
    let rest: Vec<AdapterEvent> = tokio::time::timeout(Duration::from_secs(15), stream.collect())
        .await
        .expect("stream must end promptly after cancel");
    events.extend(rest);

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnEnd { .. })),
        "adapter must emit no terminal event on cancel; got: {events:?}"
    );
    let identity = events.iter().find_map(|e| match e {
        AdapterEvent::TurnIdentity { message_id, .. } => Some(message_id.clone()),
        _ => None,
    });
    assert_eq!(
        identity.as_deref(),
        Some("key-cancelled-turn"),
        "cancel must surface turn_context.turn_id as TurnIdentity; got: {events:?}"
    );
}

/// Drives a resumed dispatch against a pre-staged rollout, cancels immediately,
/// and returns every emitted event. The shared body for the stale-tail negative
/// tests: the staged file is the *previous* dispatch's content (fixed past
/// timestamps), so the freshness guard must reject its resident key.
#[cfg(unix)]
async fn cancel_resumed_with_staged_tail(staged_content: &str) -> Vec<AdapterEvent> {
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let thread_id = "00000000-0000-7000-8000-0000000000ce";
    let date = chrono::Local::now().date_naive();
    stage_session_file(home.path(), date, thread_id, staged_content);
    let fixture_path = cwd.path().join("resume-cancel-fixture.jsonl");
    std::fs::write(&fixture_path, "// hang\n").unwrap();

    let adapter = CodexAdapter::with_binary_and_home(FAKE_CODEX, home.path());
    let token = CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let stream = adapter
        .dispatch(
            &codex_agent_resuming(thread_id, date),
            cwd.path(),
            fixture_path.to_str().unwrap(),
            Uuid::now_v7(),
            options,
        )
        .await
        .expect("dispatch should succeed");
    // Cancel immediately — the fast-cancel window where the new turn has
    // written nothing yet and the file's tail is the previous dispatch.
    token.cancel();
    tokio::time::timeout(Duration::from_secs(15), stream.collect())
        .await
        .expect("stream must end promptly after cancel")
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_of_resumed_session_ignores_completed_predecessors_key() {
    // The stale-key hazard the freshness guard exists for: a resumed session
    // cancelled before this turn's `task_started` flushed still holds the
    // PREVIOUS (completed) turn's `turn_context.turn_id`. Emitting it would
    // journal that key against the new send — conflicting with the previous
    // turn's own TurnLink and poisoning the key in the merge, permanently
    // destroying a good link. The guard must reject it: the tail turn's
    // `task_started` predates this dispatch.
    let events = cancel_resumed_with_staged_tail(concat!(
        r#"{"timestamp":"2026-01-01T00:00:00.000Z","type":"event_msg","payload":{"type":"task_started","model_context_window":258400}}"#,
        "\n",
        r#"{"timestamp":"2026-01-01T00:00:00.500Z","type":"turn_context","payload":{"turn_id":"key-previous-turn","model":"gpt-5.5"}}"#,
        "\n",
        r#"{"timestamp":"2026-01-01T00:00:10.000Z","type":"event_msg","payload":{"type":"task_complete"}}"#,
        "\n",
    ))
    .await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnIdentity { .. })),
        "a completed predecessor's key must not be emitted; got: {events:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_of_resumed_session_ignores_truncated_predecessors_key() {
    // The consecutive-cancel shape, and why the guard is temporal rather than
    // open/closed: the previous turn was itself cancelled, so its tail has NO
    // `task_complete` — it looks exactly like an in-flight turn. Only the
    // timestamp comparison (its `task_started` predates this dispatch) can
    // tell it isn't ours.
    let events = cancel_resumed_with_staged_tail(concat!(
        r#"{"timestamp":"2026-01-01T00:00:00.000Z","type":"event_msg","payload":{"type":"task_started","model_context_window":258400}}"#,
        "\n",
        r#"{"timestamp":"2026-01-01T00:00:00.500Z","type":"turn_context","payload":{"turn_id":"key-previous-cancelled-turn","model":"gpt-5.5"}}"#,
        "\n",
    ))
    .await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnIdentity { .. })),
        "a truncated predecessor's key must not be emitted; got: {events:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_with_fresh_task_started_but_no_turn_context_emits_no_identity() {
    // The window between this turn's `task_started` and its `turn_context`:
    // the freshness proof passes but no key exists yet (the `task_started`
    // reset cleared any predecessor's). No identity, no fabrication.
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let thread_id = "00000000-0000-7000-8000-0000000000cf";
    let fixture_path = cwd.path().join("cancel-nokey-fixture.jsonl");
    std::fs::write(
        &fixture_path,
        format!("{{\"type\":\"thread.started\",\"thread_id\":\"{thread_id}\"}}\n// hang\n"),
    )
    .unwrap();
    let adapter = CodexAdapter::with_binary_and_home(FAKE_CODEX, home.path());
    let token = CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let mut stream = adapter
        .dispatch(
            &codex_agent(),
            cwd.path(),
            fixture_path.to_str().unwrap(),
            Uuid::now_v7(),
            options,
        )
        .await
        .expect("dispatch should succeed");
    // Wait for the locator capture, then stage a fresh-but-keyless tail.
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(15), stream.next())
            .await
            .expect("locator capture must arrive before the timeout")
            .expect("stream must not end before the locator capture");
        if matches!(ev, AdapterEvent::SessionLocatorCaptured { .. }) {
            break;
        }
    }
    let date = chrono::Local::now().date_naive();
    stage_session_file(
        home.path(),
        date,
        thread_id,
        &format!(
            "{{\"timestamp\":\"{ts}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"model_context_window\":258400}}}}\n",
            ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        ),
    );
    token.cancel();
    let events: Vec<AdapterEvent> = tokio::time::timeout(Duration::from_secs(15), stream.collect())
        .await
        .expect("stream must end promptly after cancel");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnIdentity { .. })),
        "fresh task_started without turn_context has no key to emit; got: {events:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_sweeps_sigterm_immune_descendant() {
    // Regression guard for `terminate_then_kill`'s unconditional final group
    // SIGKILL. The spawned child IGNORES SIGTERM and holds the inherited stderr
    // pipe, while fake_codex (the parent) dies on SIGTERM. If the helper only
    // waited on the parent (conditional SIGKILL), the immune child would keep
    // stderr open and the adapter's stderr drain would block forever — this
    // test's timeout would trip. With the final group SIGKILL, the child is
    // reaped and the stream ends.
    let cwd = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let pgid_path = cwd.path().join("child.pgid");
    let fixture_path = cwd.path().join("immune-fixture.jsonl");
    let body = format!(
        "// pgid_to:{}\n// spawn_sigterm_immune_child_holding_stderr\n// hang\n",
        pgid_path.display()
    );
    std::fs::write(&fixture_path, body).unwrap();

    let adapter = CodexAdapter::with_binary_and_home(FAKE_CODEX, home.path());
    let token = CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let stream = adapter
        .dispatch(
            &codex_agent(),
            cwd.path(),
            fixture_path.to_str().unwrap(),
            Uuid::now_v7(),
            options,
        )
        .await
        .expect("dispatch should succeed");

    let leader = wait_for_pgid(&pgid_path).await;
    token.cancel();

    let events: Vec<AdapterEvent> = tokio::time::timeout(Duration::from_secs(15), stream.collect())
        .await
        .expect(
            "stream must end after cancel — the SIGTERM-immune descendant must be SIGKILLed by \
             the final group sweep, not left holding stderr",
        );

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnEnd { .. })),
        "adapter must emit no terminal event on cancel; got: {events:?}"
    );
    assert_group_reaped(leader).await;
}

#[tokio::test]
async fn deleted_working_directory_is_reported_as_such_not_as_a_missing_binary() {
    let home = tempfile::TempDir::new().unwrap();
    let deleted = tempfile::TempDir::new().unwrap();
    let cwd = deleted.path().to_path_buf();
    drop(deleted);
    let adapter = CodexAdapter::with_binary_and_home(FAKE_CODEX, home.path());
    let result = adapter
        .dispatch(
            &codex_agent(),
            &cwd,
            &fixture("text-only"),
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

/// A `/context` breakdown is Claude-only: Codex exposes no context accounting at
/// all, and the trait default refuses.
///
/// Defense in depth behind `HarnessKind::supports_context_report`. What a bypass
/// must not produce is a `/context` *prompt* — Codex answers one by writing a
/// plausible breakdown out of nothing, and a fabricated set of token counts is
/// worse than no panel (harness-behavior §3.9).
#[tokio::test]
async fn context_report_is_refused_as_an_unsupported_operation() {
    let adapter = CodexAdapter::with_binary_path(FAKE_CODEX);
    let result = adapter
        .context_report(
            &codex_agent(),
            Path::new("/tmp"),
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await;

    // `EventStream` is not `Debug`, so unwrap the error by hand.
    let Err(err) = result else {
        panic!("Codex must refuse a context report rather than returning a stream");
    };
    assert!(
        matches!(
            err,
            DispatchError::UnsupportedOperation {
                harness: HarnessKind::Codex,
                ..
            }
        ),
        "expected UnsupportedOperation, got {err:?}"
    );
}

/// The setup copy's entry, at the port the own-server tests turn off.
const SWITCHBOARD_ENTRY: &str = r#"
[mcp_servers.switchboard]
url = "http://127.0.0.1:47821/mcp"
bearer_token_env_var = "SWITCHBOARD_TOKEN"
"#;

/// The `-c` pair that turns `SWITCHBOARD_ENTRY` off for one run.
const OWN_SERVER_FLAGS: [&str; 4] = [
    "-c",
    r#"mcp_servers.switchboard.url="http://127.0.0.1:47821/mcp""#,
    "-c",
    "mcp_servers.switchboard.enabled=false",
];

/// One turn replaying `text-only`, with Switchboard's own server at port 47821
/// and `config` as the staged home's `.codex/config.toml`. The project folder
/// holds a `.codex/config.toml` naming another entry at that port, which the
/// lookup must not read. Returns the events and the arguments `fake_codex` got.
async fn turn_with_own_server(
    agent: &AgentRecord,
    config: &str,
) -> (Vec<AdapterEvent>, Vec<String>) {
    let root = tempfile::TempDir::new().unwrap();
    let home = root.path().join("home");
    let cwd = root.path().join("project");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::create_dir_all(cwd.join(".codex")).unwrap();
    std::fs::write(home.join(".codex/config.toml"), config).unwrap();
    std::fs::write(
        cwd.join(".codex/config.toml"),
        "[mcp_servers.sb_project]\nurl = \"http://127.0.0.1:47821/mcp\"\n",
    )
    .unwrap();
    let argv_path = root.path().join("argv");
    let fixture_path = root.path().join("fixture.jsonl");
    let recorded = std::fs::read_to_string(fixture("text-only")).unwrap();
    std::fs::write(
        &fixture_path,
        format!("// argv_to:{}\n{recorded}", argv_path.display()),
    )
    .unwrap();
    let options = DispatchOptions {
        own_mcp_server: Some(OwnMcpServer::new(47821)),
        ..DispatchOptions::default()
    };

    let events: Vec<AdapterEvent> = CodexAdapter::with_binary_and_home(FAKE_CODEX, &home)
        .dispatch(
            agent,
            &cwd,
            fixture_path.to_str().unwrap(),
            Uuid::now_v7(),
            options,
        )
        .await
        .expect("dispatch should succeed")
        .collect()
        .await;
    let argv = std::fs::read_to_string(&argv_path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    (events, argv)
}

fn own_server_flags_at(argv: &[String]) -> Option<usize> {
    argv.windows(OWN_SERVER_FLAGS.len())
        .position(|window| window == OWN_SERVER_FLAGS)
}

fn separator_at(argv: &[String]) -> usize {
    argv.iter()
        .position(|arg| arg == "--")
        .expect("a -- before the prompt")
}

#[cfg(unix)]
/// The `--version` answer of a stand-in that reports `version_line`, or fails
/// when `None`.
fn version_answer(version_line: Option<&str>) -> String {
    version_line.map_or_else(
        || "exit 1".to_owned(),
        |line| format!("echo '{line}'; exit 0"),
    )
}

#[cfg(unix)]
/// A stand-in for `codex` in `dir` that runs the shell commands `answer` for
/// `--version` and hands every other call to `fake_codex`.
fn codex_answering(dir: &Path, answer: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let shim = dir.join("codex");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then {answer}; fi\nexec '{FAKE_CODEX}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    shim
}

#[cfg(unix)]
/// The arguments `fake_codex` gets for one turn in a new folder, from a Codex
/// whose `--version` reports `version_line`, with `config(folder)` as the
/// staged home's `.codex/config.toml`.
async fn argv_of_a_turn(
    version_line: Option<&str>,
    config: impl FnOnce(&Path) -> String,
) -> Vec<String> {
    argv_of_a_turn_answering(&version_answer(version_line), config, |_, _| {}).await
}

#[cfg(unix)]
/// As [`argv_of_a_turn`], with `answer` as the stand-in's `--version` commands
/// and `before(adapter, folder)` run before the turn.
async fn argv_of_a_turn_answering(
    answer: &str,
    config: impl FnOnce(&Path) -> String,
    before: impl FnOnce(&CodexAdapter, &Path),
) -> Vec<String> {
    let root = tempfile::TempDir::new().unwrap();
    let home = root.path().join("home");
    let cwd = root.path().join("project");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(home.join(".codex/config.toml"), config(&cwd)).unwrap();
    let codex = codex_answering(root.path(), answer);
    let argv_path = root.path().join("argv");
    let fixture_path = root.path().join("fixture.jsonl");
    let recorded = std::fs::read_to_string(fixture("text-only")).unwrap();
    std::fs::write(
        &fixture_path,
        format!("// argv_to:{}\n{recorded}", argv_path.display()),
    )
    .unwrap();

    let adapter = CodexAdapter::with_binary_and_home(codex, &home);
    before(&adapter, &cwd);
    let events: Vec<AdapterEvent> = adapter
        .dispatch(
            &codex_agent(),
            &cwd,
            fixture_path.to_str().unwrap(),
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed")
        .collect()
        .await;
    assert!(matches!(outcome_of(&events), TurnOutcome::Completed));
    std::fs::read_to_string(&argv_path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[cfg(unix)]
#[tokio::test]
async fn a_turn_passes_trust_unless_the_user_marked_the_folder_untrusted() {
    let current = Some("codex-cli 0.170.0");
    let argv = argv_of_a_turn(current, |_| String::new()).await;
    assert!(argv.iter().any(|arg| arg == "--trust"), "{argv:?}");

    let argv = argv_of_a_turn(current, |folder| {
        format!(
            "[projects.\"{}\"]\ntrust_level = \"untrusted\"\n",
            folder.display()
        )
    })
    .await;
    assert!(!argv.iter().any(|arg| arg == "--trust"), "{argv:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_turn_passes_trust_only_to_codex_0_169_0_or_newer_or_an_unreadable_version() {
    for (version_line, trust) in [
        (Some("codex-cli 0.168.0"), false),
        (Some("codex-cli 0.169.0"), true),
        (None, true),
    ] {
        let argv = argv_of_a_turn(version_line, |_| String::new()).await;
        assert_eq!(
            argv.iter().any(|arg| arg == "--trust"),
            trust,
            "{version_line:?}: {argv:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_turn_reads_the_codex_version_in_its_own_folder() {
    // A version manager's shim can launch an older Codex in the project folder
    // than the one Switchboard's own folder gets.
    let answer = "if [ -e .codex-0.168 ]; then echo 'codex-cli 0.168.0'; else echo 'codex-cli 0.170.0'; fi; exit 0";
    let argv = argv_of_a_turn_answering(
        answer,
        |_| String::new(),
        |adapter, folder| {
            std::fs::write(folder.join(".codex-0.168"), "").unwrap();
            assert_eq!(adapter.version().as_deref(), Some("0.170.0"));
        },
    )
    .await;
    assert!(!argv.iter().any(|arg| arg == "--trust"), "{argv:?}");
}

#[tokio::test]
async fn a_turn_hands_the_process_its_context_window() {
    let agent = AgentRecord {
        compaction_limit: Some("828k".to_owned()),
        ..codex_agent()
    };
    let (_, argv) = turn_with_own_server(&agent, "").await;
    assert!(
        argv[..separator_at(&argv)]
            .windows(2)
            .any(|pair| pair == ["-c", "model_context_window=872000"]),
        "{argv:?}"
    );
}

#[tokio::test]
async fn a_first_turn_passes_the_own_server_overrides_before_the_prompt() {
    let (events, argv) = turn_with_own_server(&codex_agent(), SWITCHBOARD_ENTRY).await;

    assert!(matches!(outcome_of(&events), TurnOutcome::Completed));
    let at = own_server_flags_at(&argv).unwrap_or_else(|| panic!("flags in {argv:?}"));
    assert!(at < separator_at(&argv), "{argv:?}");
    assert!(
        !argv.iter().any(|arg| arg.contains("sb_project")),
        "a project's config file is not read: {argv:?}"
    );
}

#[tokio::test]
async fn a_resumed_turn_passes_the_own_server_overrides_before_the_prompt() {
    let date = chrono::NaiveDate::from_ymd_opt(2026, 5, 1).unwrap();
    let agent = codex_agent_resuming("00000000-0000-7000-8000-000000000001", date);

    let (events, argv) = turn_with_own_server(&agent, SWITCHBOARD_ENTRY).await;

    assert!(matches!(outcome_of(&events), TurnOutcome::Completed));
    assert_eq!(&argv[..4], ["exec", "-C", ".", "resume"], "{argv:?}");
    let at = own_server_flags_at(&argv).unwrap_or_else(|| panic!("flags in {argv:?}"));
    assert!(at < separator_at(&argv), "{argv:?}");
}

#[tokio::test]
async fn a_turn_whose_config_lookup_fails_still_runs_without_overrides() {
    let (events, argv) = turn_with_own_server(&codex_agent(), "[mcp_servers.switchboard\n").await;

    assert!(matches!(outcome_of(&events), TurnOutcome::Completed));
    assert!(
        !argv.iter().any(|arg| arg.starts_with("mcp_servers.")),
        "{argv:?}"
    );
}
