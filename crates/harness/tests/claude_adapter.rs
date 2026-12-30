use std::path::Path;

use futures::StreamExt;
use switchboard_core::{AgentRecord, HarnessKind, SessionLocator};
use switchboard_harness::{
    AdapterEvent, ClaudeCodeAdapter, ContentKind, DispatchError, DispatchOptions, FailureKind,
    HarnessAdapter, TextCapture, ToolFacet, ToolKind, Turn, TurnItem, TurnOutcome, TurnStatus,
    TurnUsage, claude_session_file_path, latest_completed_agent_text, load_claude_transcript,
};
use uuid::Uuid;

#[cfg(unix)]
use nix::unistd::{Pid, getpgid};
#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use tokio_util::sync::CancellationToken;

#[cfg(unix)]
mod common;
#[cfg(unix)]
use common::{assert_group_reaped, wait_for_pgid};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_fake_claude");
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/claude");

fn fixture(name: &str) -> String {
    format!("{FIXTURES}/{name}.jsonl")
}

fn fake_agent() -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "test-agent".to_owned(),
        harness: HarnessKind::ClaudeCode,
        session_locator: Some(SessionLocator::Uuid(Uuid::now_v7())),
        created_at: chrono::Utc::now(),
    }
}

fn adapter() -> ClaudeCodeAdapter {
    ClaudeCodeAdapter::with_binary_path(FAKE_CLAUDE)
}

async fn collect_events(
    adapter: &ClaudeCodeAdapter,
    agent: &AgentRecord,
    fixture_path: &str,
) -> Vec<AdapterEvent> {
    let turn_id = Uuid::now_v7();
    let stream = adapter
        .dispatch(
            agent,
            Path::new("/tmp"),
            fixture_path,
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed");
    stream.collect().await
}

#[tokio::test]
async fn text_only_fixture_yields_chunks_then_completed() {
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("text-only")).await;

    let chunks: Vec<&str> = events
        .iter()
        .filter_map(|e| {
            if let AdapterEvent::ContentChunk { text, .. } = e {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    assert!(!chunks.is_empty(), "expected at least one ContentChunk");
    let joined = chunks.join("");
    assert!(
        joined.contains('4'),
        "expected '4' in joined text, got: {joined:?}"
    );

    // Exactly one terminal event, and it must be Completed.
    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "expected exactly one TurnEnd");
    assert!(
        matches!(
            terminals[0],
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed), got: {terminals:?}"
    );
}

#[tokio::test]
async fn text_only_no_double_emit_from_assistant_message() {
    // The terminal `assistant` message carries the same text as the deltas.
    // The parser must emit text ONLY from text_delta events, never from the
    // assistant-message wrapper — otherwise the text would appear twice.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("text-only")).await;

    let chunk_text: String = events
        .iter()
        .filter_map(|e| {
            if let AdapterEvent::ContentChunk { text, .. } = e {
                Some(text.clone())
            } else {
                None
            }
        })
        .collect();

    // The fixture has 5 deltas that join to "Two plus two equals 4."
    // If double-emit were happening, we'd see that text repeated.
    let expected = "Two plus two equals 4.";
    assert_eq!(
        chunk_text, expected,
        "ContentChunk text should match delta stream exactly (no double-emit)"
    );
}

#[tokio::test]
async fn tool_use_fixture_yields_text_chunk_and_completed() {
    // The tool-use fixture's only text content comes from a single
    // `text_delta` ("Done."); tool input_json_delta events at the parser
    // layer are skipped. ToolStarted/ToolCompleted come from the
    // assistant/user envelopes — asserted in a dedicated test below.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("tool-use")).await;

    let chunks: Vec<&str> = events
        .iter()
        .filter_map(|e| {
            if let AdapterEvent::ContentChunk { text, .. } = e {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(chunks, vec!["Done."], "expected only the final text chunk");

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
async fn failed_turn_fixture_yields_harness_error() {
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("failed-turn")).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1);
    assert!(
        matches!(
            terminals[0],
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Failed {
                    kind: FailureKind::HarnessError,
                    ..
                },
                ..
            }
        ),
        "expected TurnEnd(Failed(HarnessError))"
    );
}

/// Claude refuses to resume another account's session with a `result` that has no
/// `result` text and exit 1, and prints the same reason on stderr. The turn shows
/// that reason once. Recorded @ 2.1.358 with the account details replaced.
#[tokio::test]
async fn a_refused_resume_shows_claudes_own_reason() {
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("resume-refused")).await;

    let outcomes: Vec<&TurnOutcome> = events
        .iter()
        .filter_map(|event| match event {
            AdapterEvent::TurnEnd { outcome, .. } => Some(outcome),
            _ => None,
        })
        .collect();
    let [TurnOutcome::Failed { kind, message }] = outcomes.as_slice() else {
        panic!("expected one failed terminal, got {outcomes:?}");
    };
    assert_eq!(*kind, FailureKind::HarnessError);
    assert!(
        message.starts_with("Failed to resume session: This session wasn't opened."),
        "{message}"
    );
    assert_eq!(message.matches("It belongs to another account").count(), 1);
}

#[tokio::test]
async fn truncated_stream_synthesizes_adapter_failure() {
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("truncated")).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(
        terminals.len(),
        1,
        "adapter must synthesize exactly one TurnEnd"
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
        "expected TurnEnd(Failed(AdapterFailure)) for truncated stream"
    );
}

#[tokio::test]
async fn malformed_json_synthesizes_adapter_failure() {
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("malformed-json")).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1);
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
                "message should mention malformed JSON, got: {message:?}"
            );
        }
        other => panic!("expected TurnEnd(Failed(AdapterFailure)), got: {other:?}"),
    }
}

#[tokio::test]
async fn malformed_json_after_success_result_keeps_folded_telemetry() {
    // A stream glitch AFTER a successful cycle (a shape only possible now
    // that the read loop stays open across background-agent cycles): the
    // turn fails, but the already-folded whole-dispatch telemetry — usage,
    // cost, and the cost-join key — must survive onto the failure terminal
    // instead of being discarded. Partial work is still billed.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("malformed-after-result")).await;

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
            usage: Some(usage),
            stable_message_id,
            ..
        } => {
            assert!(
                message.contains("malformed JSON"),
                "failure cause preserved, got: {message:?}"
            );
            assert!(
                (usage.total_cost_usd.unwrap() - 0.03).abs() < f64::EPSILON,
                "folded cost survives the glitch"
            );
            assert_eq!(
                stable_message_id.as_deref(),
                Some("msg_glitch01"),
                "cost-join key survives the glitch"
            );
        }
        other => panic!("expected Failed(AdapterFailure) with folded telemetry, got: {other:?}"),
    }
}

#[tokio::test]
async fn exit1_after_success_result_fails_the_turn() {
    // The exit-status gate: a successful `result` followed by a non-zero
    // process exit is a dispatch that did NOT finish — a kill between
    // background-agent cycles leaves exactly this shape behind. Completing it
    // would silently feed forwards/workflows a partial answer as
    // authoritative, so the single terminal must be Failed (carrying the
    // folded telemetry — partial work is still billed).
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("exit1-after-completed")).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one terminal event");
    match terminals[0] {
        AdapterEvent::TurnEnd {
            outcome:
                TurnOutcome::Failed {
                    kind: FailureKind::HarnessError,
                    message,
                },
            usage,
            ..
        } => {
            assert!(
                message.contains("exited with code 1"),
                "message names the exit status, got: {message:?}"
            );
            assert!(
                message.contains("dispatch incomplete"),
                "message says the dispatch did not finish, got: {message:?}"
            );
            assert!(
                usage.is_some(),
                "folded telemetry survives onto the failure terminal"
            );
        }
        other => panic!("expected TurnEnd(Failed(HarnessError)), got: {other:?}"),
    }
}

#[tokio::test]
async fn background_agent_dispatch_completes_as_one_turn() {
    // A real (sanitized) background-agent capture: two init→result cycles,
    // task-lifecycle system events, a parent_tool_use_id-tagged relayed
    // record, and BOTH results exit-batched at the very end. One dispatch =
    // one turn: exactly one TurnEnd, Completed, after all content.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("background-agent")).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "one dispatch = one terminal");
    assert!(matches!(
        terminals[0],
        AdapterEvent::TurnEnd {
            outcome: TurnOutcome::Completed,
            ..
        }
    ));

    // Every cycle's text reaches the consumer — the capture's cycles end
    // "waiting" and "done" respectively.
    let joined: String = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk {
                kind: ContentKind::Text,
                text,
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        joined.contains("waiting"),
        "cycle-1 text present: {joined:?}"
    );
    assert!(joined.contains("done"), "cycle-2 text present: {joined:?}");
    assert!(
        joined.contains("waiting\n\ndone"),
        "block separator between cycles: {joined:?}"
    );

    // The terminal is the LAST event — no content or liveness after it.
    assert!(
        matches!(events.last(), Some(AdapterEvent::TurnEnd { .. })),
        "terminal arrives after all content"
    );

    // The task lifecycle keeps the heartbeat armed through the background
    // wait: the tracked subtypes as typed task events, the rest (task_updated,
    // status, the intermediate result) as Liveness.
    assert!(
        events.iter().any(|e| matches!(
            e,
            AdapterEvent::TaskStarted { task_id, .. } if task_id == "a5f72cb38c72f0202"
        )),
        "task_started surfaces as a task event"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AdapterEvent::TaskEnded { task_id, .. } if task_id == "a5f72cb38c72f0202"
        )),
        "task_notification ends it"
    );
    let liveness_count = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::Liveness { .. }))
        .count();
    assert!(
        liveness_count >= 3,
        "task_updated, status, and the intermediate result re-arm the heartbeat; got {liveness_count}"
    );

    // N init cycles → N SessionMeta events; consumers overwrite idempotently.
    let session_metas = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::SessionMeta { .. }))
        .count();
    assert_eq!(session_metas, 2, "one SessionMeta per init cycle");
}

#[tokio::test]
async fn tasks_surface_their_lifecycle_in_stream_order() {
    // A real (sanitized) capture: a background sub-agent reports progress and
    // starts a background command of its own, which the process tears down
    // ("stopped") after the final result. Every task event arrives, in stream
    // order, before the one terminal, which comes at the process's exit.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("background-task-progress")).await;

    let tasks: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::TaskStarted {
                task_id,
                description,
                tool_use_id,
                ..
            } => Some(format!(
                "started {task_id} by {}: {description}",
                tool_use_id.as_deref().unwrap_or("-")
            )),
            AdapterEvent::TaskProgress {
                task_id, activity, ..
            } => Some(format!("progress {task_id}: {activity}")),
            AdapterEvent::TaskEnded { task_id, .. } => Some(format!("ended {task_id}")),
            _ => None,
        })
        .collect();
    assert_eq!(
        tasks,
        [
            "started a7cb77a05059e4590 by toolu_01B1AN52bDdxfyrLDXQrrXJx: Sleep 45 then reply ok",
            "progress a7cb77a05059e4590: Running Sleep for 45 seconds",
            "progress a7cb77a05059e4590: Running Sleep for 45 seconds",
            "started bzggpsjub by toolu_01755n1P4CQTutKzmDT4pj49: Sleep for 45 seconds",
            "ended a7cb77a05059e4590",
            "ended bzggpsjub",
        ]
    );
    // A background launch returns at once: the Agent call that started the
    // sub-agent closes before the sub-agent's task ends, so the task is
    // reported as work running apart from the agent.
    let position = |wanted: &dyn Fn(&AdapterEvent) -> bool| {
        events.iter().position(wanted).expect("event present")
    };
    let call_closed = position(
        &|e| matches!(e, AdapterEvent::ToolCompleted { tool_use_id, .. } if tool_use_id == "toolu_01B1AN52bDdxfyrLDXQrrXJx"),
    );
    let task_ended = position(
        &|e| matches!(e, AdapterEvent::TaskEnded { task_id, .. } if task_id == "a7cb77a05059e4590"),
    );
    assert!(call_closed < task_ended, "the launch call closes first");
    let terminals = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .count();
    assert_eq!(terminals, 1, "one dispatch = one terminal");
    assert!(
        matches!(
            events.last(),
            Some(AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            })
        ),
        "the terminal follows the post-result task events"
    );
}

#[tokio::test]
async fn background_agent_interleaved_results_still_one_turn_with_final_telemetry() {
    // The sharp ordering from the two-agent capture: results flush
    // MID-stream (back-to-back, divergent telemetry), then another full
    // cycle follows. The old break-on-first-terminal behavior never even
    // read the third cycle; now it streams and the single terminal carries
    // the FINAL result's whole-dispatch telemetry.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("background-agent-interleaved")).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "one dispatch = one terminal");

    let joined: String = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk {
                kind: ContentKind::Text,
                text,
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        joined.contains("Both research passes are done."),
        "content AFTER the intermediate results still streams: {joined:?}"
    );

    match terminals[0] {
        AdapterEvent::TurnEnd {
            outcome: TurnOutcome::Completed,
            usage: Some(usage),
            stable_message_id,
            first_message_id,
            ..
        } => {
            // Kept-last fold: the final result's aggregate wins.
            assert!(
                (usage.total_cost_usd.unwrap() - 0.14).abs() < f64::EPSILON,
                "dispatch total from the final result, not the first"
            );
            assert_eq!(usage.output_tokens, 45, "final modelUsage aggregate");
            // Whole-dispatch identity: first cycle's first message id (dedup
            // key), last cycle's message id (cost-join key).
            assert_eq!(first_message_id.as_deref(), Some("msg_bg_cycle1"));
            assert_eq!(stable_message_id.as_deref(), Some("msg_bg_cycle3"));
        }
        other => panic!("expected Completed terminal with folded usage, got {other:?}"),
    }
}

#[tokio::test]
async fn exit1_after_notification_fails_the_turn() {
    // The kill-between-cycles shape end-to-end: a success result, then a
    // task notification (a new cycle is coming), then the process dies. The
    // stashed Completed terminal must NOT be emitted — the exit-status gate
    // fails the turn.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("exit1-after-notification")).await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one terminal event");
    assert!(
        matches!(
            terminals[0],
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Failed {
                    kind: FailureKind::HarnessError,
                    ..
                },
                ..
            }
        ),
        "dirty exit after an intermediate result fails the turn, got {:?}",
        terminals[0]
    );
}

#[tokio::test]
async fn binary_not_found_returns_dispatch_error() {
    let bad_adapter =
        ClaudeCodeAdapter::with_binary_path("/nonexistent/path/to/claude-does-not-exist");
    let agent = fake_agent();
    let turn_id = Uuid::now_v7();
    let result = bad_adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "hi",
            turn_id,
            DispatchOptions::default(),
        )
        .await;
    match result {
        Err(DispatchError::BinaryNotFound) => {}
        Err(other) => panic!("expected BinaryNotFound, got: {other}"),
        Ok(_) => panic!("expected Err(BinaryNotFound), got Ok"),
    }
}

#[tokio::test]
async fn deleted_working_directory_is_reported_as_such_not_as_a_missing_binary() {
    // The OS reports a vanished cwd and a missing executable identically at
    // spawn (`NotFound`). With a real binary and a directory that was deleted
    // after the project was created, the error must name the directory.
    let deleted = tempfile::TempDir::new().unwrap();
    let cwd = deleted.path().to_path_buf();
    drop(deleted);
    let agent = fake_agent();
    let result = adapter()
        .dispatch(
            &agent,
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

#[tokio::test]
async fn text_only_fixture_emits_session_meta_and_rate_limit_event() {
    // The text-only fixture starts with `system/init` (→ SessionMeta) and
    // includes one `rate_limit_event` line (→ RateLimitEvent). Both events
    // are first-class emissions.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("text-only")).await;

    let session_meta = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::SessionMeta { .. }));
    assert!(
        session_meta.is_some(),
        "expected SessionMeta from system/init line"
    );
    if let Some(AdapterEvent::SessionMeta {
        model,
        harness_version,
        ..
    }) = session_meta
    {
        assert!(!model.is_empty(), "model should be populated");
        assert!(
            !harness_version.is_empty(),
            "harness_version should be populated"
        );
    }

    let rate_limit = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::RateLimitEvent { .. }));
    assert!(
        rate_limit.is_some(),
        "expected RateLimitEvent from in-stream rate_limit_event line"
    );
}

#[tokio::test]
async fn tool_use_fixture_emits_tool_started_and_tool_completed() {
    // The tool-use fixture has an `assistant` envelope carrying a `tool_use`
    // block (→ ToolStarted) and a `user` envelope carrying a `tool_result`
    // (→ ToolCompleted). Both must surface alongside the existing
    // ContentChunk ("Done.") and TurnEnd events.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("tool-use")).await;

    let tool_started = events.iter().find_map(|e| {
        if let AdapterEvent::ToolStarted {
            tool_use_id,
            name,
            kind,
            ..
        } = e
        {
            Some((tool_use_id.clone(), name.clone(), *kind))
        } else {
            None
        }
    });
    let (started_id, name, kind) = tool_started.expect("expected ToolStarted from tool_use block");
    assert_eq!(name, "Bash");
    assert_eq!(kind, ToolKind::Builtin);

    let tool_completed = events.iter().find_map(|e| {
        if let AdapterEvent::ToolCompleted {
            tool_use_id,
            output,
            is_error,
            ..
        } = e
        {
            Some((tool_use_id.clone(), output.clone(), *is_error))
        } else {
            None
        }
    });
    let (completed_id, output, is_error) =
        tool_completed.expect("expected ToolCompleted from tool_result block");
    assert_eq!(
        completed_id, started_id,
        "tool_use_id should pair across started/completed"
    );
    assert!(output.contains("hello"), "got output: {output:?}");
    assert!(!is_error);
}

#[tokio::test]
async fn with_usage_fixture_populates_turn_end_usage() {
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("with-usage")).await;

    let turn_end = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("expected a TurnEnd");
    let AdapterEvent::TurnEnd {
        outcome,
        usage: Some(usage),
        ..
    } = turn_end
    else {
        panic!("expected TurnEnd with Some(usage), got: {turn_end:?}");
    };
    assert!(matches!(outcome, TurnOutcome::Completed));
    assert!(usage.input_tokens > 0);
    assert!(usage.output_tokens > 0);
    assert!(usage.context_window.is_some_and(|c| c > 0));
    assert!(usage.total_cost_usd.is_some_and(|c| c > 0.0));
}

#[tokio::test]
async fn text_only_content_chunks_carry_text_kind() {
    // Invariant: no ContentChunk emitted carries kind: Thinking — all
    // real-fixture chunks are ContentKind::Text.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("text-only")).await;

    let any_non_text = events.iter().any(|e| {
        matches!(
            e,
            AdapterEvent::ContentChunk {
                kind: ContentKind::Thinking,
                ..
            }
        )
    });
    assert!(!any_non_text, "no ContentChunk should carry kind=Thinking");
}

#[cfg(unix)]
#[tokio::test]
async fn adapter_spawns_child_in_its_own_process_group() {
    // Process-group spawn invariant — future cancellation work needs the
    // child in its own process group for a `killpg`-style teardown. This
    // test routes through `ClaudeCodeAdapter::dispatch` (NOT a direct
    // Command spawn) so it actually guards
    // `claude_code.rs:command.process_group(0)`. fake_claude honors a
    // `// pgid_to:<path>` directive, writing its own pgid; the test reads
    // the file and asserts it differs from the parent's pgid.
    let parent_pgid = getpgid(None).expect("getpgid(self) should succeed");

    let tempdir = tempfile::TempDir::new().expect("tempdir");
    let pgid_path = tempdir.path().join("child.pgid");
    let fixture_path = tempdir.path().join("pgid-fixture.jsonl");

    let base = std::fs::read_to_string(fixture("text-only")).expect("read text-only fixture");
    let fixture_with_directive = format!("// pgid_to:{}\n{base}", pgid_path.display());
    std::fs::write(&fixture_path, fixture_with_directive).expect("write pgid fixture");

    let agent = fake_agent();
    let _events = collect_events(
        &adapter(),
        &agent,
        fixture_path.to_str().expect("utf-8 path"),
    )
    .await;

    let child_pgid_raw = std::fs::read_to_string(&pgid_path)
        .expect("fake_claude should have written its pgid")
        .trim()
        .parse::<i32>()
        .expect("pgid file should contain a single decimal integer");
    let child_pgid = Pid::from_raw(child_pgid_raw);

    assert_ne!(
        child_pgid, parent_pgid,
        "child should be in its own process group (parent_pgid={parent_pgid}, child_pgid={child_pgid})"
    );
}

#[tokio::test]
async fn child_with_blocking_stdin_read_still_terminates() {
    // Property test for the existing Stdio::null() convention. The fixture
    // starts with `// read_stdin`, which makes fake_claude block on stdin to
    // EOF before streaming. The adapter MUST set Stdio::null() so the read
    // returns immediately; otherwise this test hangs.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("stdin-reader")).await;

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("subprocess should have terminated cleanly with a TurnEnd");
    assert!(matches!(
        terminal,
        AdapterEvent::TurnEnd {
            outcome: TurnOutcome::Completed,
            ..
        }
    ));
}

#[tokio::test]
async fn stderr_drain_no_deadlock() {
    // fake_claude always writes to stderr. This test verifies the adapter
    // completes (no deadlock) when the subprocess produces stderr output.
    // Uses the text-only fixture so we know the stream completes cleanly.
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture("text-only")).await;
    assert!(
        !events.is_empty(),
        "should have received events despite stderr output"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
    );
}

/// Build a fixture (in `tempdir`) that writes its pgid, optionally emits the
/// first real stream line, then `// hang`s (parked read). Dispatch it with a
/// fresh token, wait for the child to spawn, fire the token, and return the
/// events the adapter emitted before the stream closed.
#[cfg(unix)]
async fn dispatch_then_cancel(emit_a_line: bool) -> Vec<AdapterEvent> {
    let tempdir = tempfile::TempDir::new().expect("tempdir");
    let pgid_path = tempdir.path().join("child.pgid");
    let fixture_path = tempdir.path().join("cancel-fixture.jsonl");

    // The child is what makes the whole-group check prove something: with the
    // fake alone in its group, killing just the fake would also empty it.
    let mut body = format!(
        "// pgid_to:{}\n// spawn_child_holding_stderr\n",
        pgid_path.display()
    );
    if emit_a_line {
        let base = std::fs::read_to_string(fixture("text-only")).expect("read fixture");
        let first = base.lines().find(|l| !l.trim().is_empty()).expect("a line");
        body.push_str(first);
        body.push('\n');
    }
    body.push_str("// hang\n");
    std::fs::write(&fixture_path, body).expect("write cancel fixture");

    let agent = fake_agent();
    let token = CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let stream = adapter()
        .dispatch(
            &agent,
            Path::new("/tmp"),
            fixture_path.to_str().expect("utf-8 path"),
            Uuid::now_v7(),
            options,
        )
        .await
        .expect("dispatch should succeed");

    // Cancel only once the child is live and parked.
    let leader = wait_for_pgid(&pgid_path).await;
    token.cancel();

    let events: Vec<AdapterEvent> = tokio::time::timeout(Duration::from_secs(15), stream.collect())
        .await
        .expect("stream must end promptly after cancel, not hang");

    assert_group_reaped(leader).await;
    events
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_mid_stream_kills_group_and_emits_no_terminal() {
    // The adapter's contract on cancel: kill the process group and end the
    // stream with NO terminal event of any kind (the dispatcher synthesizes
    // `Cancelled`). Anything terminal here would be the adapter violating its
    // own contract.
    let events = dispatch_then_cancel(/* emit_a_line */ true).await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnEnd { .. })),
        "adapter must emit no terminal event on cancel; got: {events:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_pre_first_output_kills_group_and_emits_no_terminal() {
    // Cancellation before the harness produced any output: the read is parked,
    // and `select!` must still observe the token. No events at all, group reaped.
    let events = dispatch_then_cancel(/* emit_a_line */ false).await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnEnd { .. })),
        "adapter must emit no terminal event on pre-output cancel; got: {events:?}"
    );
}

/// A `cost-state` record for `session_id`: the running totals Claude saved when
/// the session's previous process exited (shape as written by 2.1.280).
fn saved_cost_state(session_id: Uuid) -> String {
    serde_json::json!({
        "type": "cost-state",
        "sessionId": session_id.to_string(),
        "totalCostUSD": 0.107_895_600_000_000_01,
        "modelUsage": {
            "claude-opus-5-5": {
                "inputTokens": 2,
                "outputTokens": 4,
                "cacheReadInputTokens": 10118,
                "cacheCreationInputTokens": 13223,
                "webSearchRequests": 0,
                "costUSD": 0.107_895_600_000_000_01,
            }
        },
    })
    .to_string()
}

/// A resumed dispatch's stream on a seeding CLI: its `result` reports the
/// session so far (turn 2 of a real 2.1.280 Opus 5.5 session), and the
/// `// home_to:` directive records the `HOME` the child ran under.
fn seeded_turn_fixture(dir: &Path, home_report: &Path) -> String {
    let path = dir.join("seeded-turn.jsonl");
    let lines = [
        format!("// home_to:{}", home_report.display()),
        r#"{"type":"system","subtype":"init","model":"claude-opus-5-5","claude_code_version":"2.1.280"}"#.to_owned(),
        r#"{"type":"result","subtype":"success","is_error":false,"result":"ack","usage":{"input_tokens":2,"output_tokens":276,"cache_read_input_tokens":11786,"cache_creation_input_tokens":11597},"modelUsage":{"claude-opus-5-5":{"inputTokens":4,"outputTokens":280,"cacheReadInputTokens":21904,"cacheCreationInputTokens":24820,"webSearchRequests":0,"costUSD":0.2085568,"contextWindow":1000000}},"total_cost_usd":0.2085568}"#.to_owned(),
    ];
    std::fs::write(&path, lines.join("\n") + "\n").expect("write fixture");
    path.to_string_lossy().into_owned()
}

fn write_session_file(home: &Path, cwd: &Path, session_id: Uuid, content: &str) {
    let path = claude_session_file_path(home, cwd, &session_id);
    std::fs::create_dir_all(path.parent().expect("session dir")).expect("mkdir");
    std::fs::write(path, content).expect("write session file");
}

fn terminal_usage(events: &[AdapterEvent]) -> TurnUsage {
    events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                usage,
                ..
            } => usage.clone(),
            _ => None,
        })
        .expect("a completed TurnEnd carrying usage")
}

/// Dispatch `agent` through `fake_claude` under a temporary home, returning the
/// terminal usage and the `HOME` the child reported.
async fn dispatch_seeded(
    agent: &AgentRecord,
    home: &Path,
    cwd: &Path,
    scratch: &Path,
) -> (TurnUsage, String) {
    let home_report = scratch.join("home.txt");
    let fixture = seeded_turn_fixture(scratch, &home_report);
    let events: Vec<AdapterEvent> = adapter()
        .with_home_dir(home)
        .dispatch(
            agent,
            cwd,
            &fixture,
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed")
        .collect()
        .await;
    let child_home = std::fs::read_to_string(&home_report).expect("child reported HOME");
    (terminal_usage(&events), child_home.trim().to_owned())
}

/// No stream event of a real turn reports the limit, so this is what shows a
/// turn's process receives it.
#[tokio::test]
async fn a_turn_hands_the_process_its_compaction_limit() {
    let scratch = tempfile::TempDir::new().unwrap();
    let argv_path = scratch.path().join("argv");
    let fixture_path = scratch.path().join("turn.jsonl");
    let recorded = std::fs::read_to_string(fixture("text-only")).unwrap();
    std::fs::write(
        &fixture_path,
        format!("// argv_to:{}\n{recorded}", argv_path.display()),
    )
    .unwrap();
    let agent = AgentRecord {
        model: Some("opus".to_owned()),
        compaction_limit: Some("500k".to_owned()),
        ..fake_agent()
    };

    let events: Vec<AdapterEvent> = adapter()
        .with_home_dir(scratch.path())
        .dispatch(
            &agent,
            scratch.path(),
            fixture_path.to_str().unwrap(),
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed")
        .collect()
        .await;

    assert!(!events.is_empty());
    let argv = std::fs::read_to_string(&argv_path).unwrap();
    let argv: Vec<&str> = argv.lines().collect();
    assert!(
        argv.windows(2)
            .any(|pair| pair == ["--autocompact", "500000"]),
        "{argv:?}"
    );
}

#[tokio::test]
async fn a_resumed_dispatch_reports_its_own_usage_from_the_seed_it_resumes() {
    // The wiring end to end: the adapter finds the session file under its home,
    // resumes it, reads the saved totals before the child starts, and the
    // terminal reports the result minus that seed. The child runs under the
    // same home, so both sides read one file.
    let home = tempfile::TempDir::new().expect("home");
    let cwd = tempfile::TempDir::new().expect("cwd");
    let scratch = tempfile::TempDir::new().expect("scratch");
    let cwd = cwd.path().canonicalize().expect("canonical cwd");
    let agent = fake_agent();
    let Some(SessionLocator::Uuid(session_id)) = agent.session_locator else {
        panic!("fake_agent has a uuid locator");
    };
    write_session_file(
        home.path(),
        &cwd,
        session_id,
        &(saved_cost_state(session_id) + "\n"),
    );

    let (usage, child_home) = dispatch_seeded(&agent, home.path(), &cwd, scratch.path()).await;

    assert_eq!(usage.output_tokens, 276, "280 reported - 4 saved");
    assert_eq!(usage.input_tokens, 2);
    let cost = usage.total_cost_usd.expect("cost reported");
    assert!(
        (cost - 0.100_661_2).abs() < 1e-9,
        "turn's own cost, got {cost}"
    );
    assert_eq!(child_home, home.path().to_string_lossy());
}

#[tokio::test]
async fn a_forks_first_dispatch_is_reduced_by_its_parents_seed() {
    // A fork's materializing turn resumes the parent, and Claude seeds it from
    // the parent's saved totals; the fork has no file of its own yet.
    let home = tempfile::TempDir::new().expect("home");
    let cwd = tempfile::TempDir::new().expect("cwd");
    let scratch = tempfile::TempDir::new().expect("scratch");
    let cwd = cwd.path().canonicalize().expect("canonical cwd");
    let parent_session = Uuid::now_v7();
    let mut agent = fake_agent();
    agent.forked_from_session = Some(parent_session);
    write_session_file(
        home.path(),
        &cwd,
        parent_session,
        &(saved_cost_state(parent_session) + "\n"),
    );

    let (usage, _) = dispatch_seeded(&agent, home.path(), &cwd, scratch.path()).await;

    assert_eq!(usage.output_tokens, 276);
    assert!((usage.total_cost_usd.expect("cost") - 0.100_661_2).abs() < 1e-9);
}

#[tokio::test]
async fn a_first_dispatch_subtracts_nothing() {
    // No session file: `--session-id`, no resume, nothing seeded — even if a
    // file for some other session holds saved totals.
    let home = tempfile::TempDir::new().expect("home");
    let cwd = tempfile::TempDir::new().expect("cwd");
    let scratch = tempfile::TempDir::new().expect("scratch");
    let cwd = cwd.path().canonicalize().expect("canonical cwd");
    let other = Uuid::now_v7();
    write_session_file(home.path(), &cwd, other, &(saved_cost_state(other) + "\n"));

    let (usage, _) = dispatch_seeded(&fake_agent(), home.path(), &cwd, scratch.path()).await;

    assert_eq!(usage.output_tokens, 280, "reported unchanged");
    assert!((usage.total_cost_usd.expect("cost") - 0.208_556_8).abs() < 1e-9);
}

/// Run a recorded stream through the real adapter and parser into the
/// dispatcher's capture type, and read the paired session file the same run
/// wrote. Returns `(live, disk)`.
async fn live_and_disk_text(recording: &str) -> (String, String) {
    let agent = fake_agent();
    let events = collect_events(&adapter(), &agent, &fixture(recording)).await;
    assert!(
        events.iter().any(|e| matches!(
            e,
            AdapterEvent::ToolStarted {
                facet: ToolFacet::Findings(_),
                ..
            }
        )),
        "{recording} must reach the capture as a findings call"
    );
    let mut capture = TextCapture::default();
    for event in &events {
        capture.observe(event);
    }

    let home = tempfile::TempDir::new().expect("home");
    let cwd = tempfile::TempDir::new().expect("cwd");
    let session_id = Uuid::now_v7();
    let path = claude_session_file_path(
        home.path(),
        &cwd.path().canonicalize().unwrap(),
        &session_id,
    );
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::copy(format!("{FIXTURES}/{recording}.session.jsonl"), &path).unwrap();
    let loaded = load_claude_transcript(home.path(), cwd.path(), session_id, agent.id)
        .expect("load the paired session file");
    let disk = latest_completed_agent_text(&loaded.turns).expect("a completed agent turn");
    (capture.finish(), disk)
}

/// The forwarded-text contract end to end, on real recorded turns: the text a
/// forward gets from a busy agent (live capture) must equal what it gets from
/// an idle one (session-file read), byte-for-byte. This recording has the
/// review first and text after, so it proves the parser's separator after a
/// review fits the capture.
#[tokio::test]
async fn report_findings_live_capture_matches_the_session_file_read() {
    let (live, disk) = live_and_disk_text("report-findings").await;
    assert!(
        live.starts_with("**Code review · low · 2 findings**"),
        "{live}"
    );
    assert!(live.ends_with("\n\nack"), "{live}");
    assert_eq!(live, disk);
}

/// Text, then a review, then text: proves the capture's separator before a
/// review and the parser's separator after it fit together.
#[tokio::test]
async fn text_first_report_findings_live_capture_matches_the_session_file_read() {
    let (live, disk) = live_and_disk_text("report-findings-text-first").await;
    assert!(
        live.starts_with("I'm starting the review now.\n\n**Code review · medium · 1 finding**\n\n1. `src/probe.py:7` · correctness\n"),
        "{live}"
    );
    assert!(
        live.ends_with("Failure scenario: Probe scenario.\n\nack"),
        "{live}"
    );
    assert_eq!(live, disk);
}

/// An agent made on Fable 5.1 keeps its session when the `fable` alias moves to
/// Fable 5.2, so its next turn resumes that session on 5.2. Recorded from that
/// sequence, then sanitized and trimmed of housekeeping records: one turn on
/// CLI 2.1.312 (`fable` resolved to 5.1; a redacted thinking block and a tool
/// call), then one on 2.1.321 (`fable` resolved to 5.2). The file mixes both
/// models, and each turn must reload on its own.
#[test]
fn fable_5_1_session_resumed_on_fable_5_2_reloads_each_turn_on_its_model() {
    type AgentTurnView<'a> = (
        Option<&'a str>,
        Option<&'a str>,
        &'a TurnStatus,
        &'a [TurnItem],
    );
    let home = tempfile::TempDir::new().expect("home");
    let cwd = tempfile::TempDir::new().expect("cwd");
    let cwd = cwd.path().canonicalize().expect("canonical cwd");
    let session_id = Uuid::now_v7();
    let recording =
        std::fs::read_to_string(format!("{FIXTURES}/fable-5-1-resumed-on-5-2.session.jsonl"))
            .expect("read fixture");
    write_session_file(home.path(), &cwd, session_id, &recording);

    let loaded = load_claude_transcript(home.path(), &cwd, session_id, fake_agent().id)
        .expect("load the recorded session");

    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(loaded.turns.len(), 4, "{:#?}", loaded.turns);
    let agent_turns: Vec<AgentTurnView<'_>> = loaded
        .turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::Agent {
                model,
                effort,
                status,
                items,
                ..
            } => Some((
                model.as_deref(),
                effort.as_deref(),
                status,
                items.as_slice(),
            )),
            _ => None,
        })
        .collect();
    let [
        (model_51, effort_51, status_51, items_51),
        (model_52, effort_52, status_52, items_52),
    ] = agent_turns.as_slice()
    else {
        panic!("expected two agent turns, got {agent_turns:#?}");
    };

    assert_eq!(*model_51, Some("claude-fable-5-1"));
    assert_eq!(*effort_51, Some("low"));
    assert_eq!(**status_51, TurnStatus::Complete);
    assert!(
        items_51.iter().any(|item| matches!(
            item,
            TurnItem::Tool { name, output: Some(output), .. } if name == "Bash" && output == "checked"
        )),
        "{items_51:#?}"
    );
    assert!(
        matches!(items_51.last(), Some(TurnItem::Text { kind: ContentKind::Text, text }) if text == "yes"),
        "{items_51:#?}"
    );
    // The 5.1 thinking block is redacted to empty text, which reloads as no item.
    assert!(
        !items_51.iter().any(|item| matches!(
            item,
            TurnItem::Text {
                kind: ContentKind::Thinking,
                ..
            }
        )),
        "{items_51:#?}"
    );

    assert_eq!(*model_52, Some("claude-fable-5-2"));
    assert_eq!(*effort_52, Some("low"));
    assert_eq!(**status_52, TurnStatus::Complete);
    assert!(
        matches!(items_52, [TurnItem::Text { kind: ContentKind::Text, text }] if text == "ack"),
        "{items_52:#?}"
    );
}
