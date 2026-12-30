/// Live integration tests gated behind `#[ignore]`.
///
/// Run with: `make test-live`
///
/// Requires `claude`, `codex`, and/or `agy` installed and authenticated.
/// Developer-local only — not run in CI. See `AGENTS.md` "Live testing
/// against real harnesses" for the policy.
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use futures::StreamExt;
use serde::Deserialize;
use serde_json::json;
use switchboard_core::{AgentRecord, HarnessKind, SessionLocator};
use switchboard_harness::antigravity::model_catalog;
use switchboard_harness::antigravity::parser::MISSING_TOOL_RESULT_OUTPUT;
use switchboard_harness::antigravity::paths as agy_paths;
use switchboard_harness::model_list;
use switchboard_harness::{
    AdapterEvent, AntigravityAdapter, CODEX_FORK_TIMEOUT, ClaudeCodeAdapter, CodexAdapter,
    CodexRunFlags, ContentKind, ContextWindowSource, DispatchOptions, EditChange, EditPair,
    EditedFile, FailureKind, HarnessAdapter, RateLimitSource, ToolFacet, Turn, TurnItem,
    TurnOutcome, TurnUsage, UserPromptSource, claude_session_file_path,
    find_codex_session_file_for_attach, fork_codex_session, load_antigravity_transcript,
    load_claude_transcript, load_codex_transcript,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

#[derive(Deserialize)]
struct ClaudeCatalog {
    models: Vec<ClaudeCatalogModel>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeCatalogModel {
    value: String,
    resolved_model: Option<String>,
    supports_effort: Option<bool>,
    supported_effort_levels: Option<BTreeSet<String>>,
}

async fn claude_initial_model_catalog() -> ClaudeCatalog {
    let scratch = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("claude")
        .args([
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--safe-mode",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--tools",
            "",
        ])
        .current_dir(scratch.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("claude must be on PATH");
    let request = json!({
        "type": "control_request",
        "request_id": "model-catalog",
        "request": {"subtype": "initialize", "hooks": null},
    });
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let result = tokio::time::timeout(Duration::from_secs(25), async {
        stdin
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        while let Some(line) = lines.next_line().await.unwrap() {
            let frame: serde_json::Value =
                serde_json::from_str(&line).expect("Claude emits stream JSON");
            let reply = &frame["response"];
            if frame["type"] == "control_response" && reply["request_id"] == "model-catalog" {
                assert_eq!(reply["subtype"], "success", "Claude initialization failed");
                return serde_json::from_value(reply["response"].clone())
                    .expect("Claude initialization lists models");
            }
        }
        panic!("Claude exited before replying to initialize");
    })
    .await
    .expect("Claude initialization timed out");
    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(6), child.wait())
        .await
        .expect("Claude did not exit after closing stdin")
        .unwrap();
    assert!(
        status.success(),
        "Claude initialization exited with {status}"
    );
    result
}

fn claude_catalog_differences(table: &model_list::ModelList, cli: &ClaudeCatalog) -> Vec<String> {
    let mut differences = Vec::new();
    for model in table.callable_models() {
        let mut rows = cli
            .models
            .iter()
            .filter(|row| model_list::claude_base_model_id(&row.value) == model.value)
            .peekable();
        if rows.peek().is_none() {
            if let Some(target) = &model.target {
                differences.push(format!(
                    "{}: expected target {target:?}, observed no row",
                    model.value
                ));
            }
            continue;
        }

        let expected_levels: BTreeSet<_> = table
            .efforts_for(&model.value)
            .unwrap()
            .iter()
            .cloned()
            .collect();
        let expected_support = !expected_levels.is_empty();
        for row in rows {
            let observed_target = row.resolved_model.as_deref();
            if let Some(target) = model.target.as_deref()
                && observed_target != Some(target)
            {
                differences.push(format!(
                    "{}: expected target {target:?}, observed target {:?}",
                    row.value,
                    observed_target.unwrap_or("<missing>")
                ));
                continue;
            }
            let levels_match = if expected_support {
                row.supported_effort_levels.as_ref() == Some(&expected_levels)
            } else {
                row.supported_effort_levels
                    .as_ref()
                    .is_none_or(BTreeSet::is_empty)
            };
            if !levels_match
                || row
                    .supports_effort
                    .is_some_and(|support| support != expected_support)
            {
                differences.push(format!(
                    "{} (resolved to {:?}): expected supportsEffort={expected_support} and levels {expected_levels:?}, observed supportsEffort={:?} and levels {:?}",
                    row.value,
                    observed_target.unwrap_or("<missing>"),
                    row.supports_effort,
                    row.supported_effort_levels
                ));
            }
        }
    }
    differences
}

#[tokio::test]
#[ignore = "requires signed-in first-party Claude Code with default aliases and SDK model metadata — run with: make test-live-claude"]
async fn live_claude_model_table_matches_the_cli_model_list() {
    let cli = claude_initial_model_catalog().await;
    let table = model_list::claude_code().expect("claudeCodeModels.json parses");
    let differences = claude_catalog_differences(table, &cli);
    assert!(
        differences.is_empty(),
        "Claude's catalog differs from the first-party defaults in claudeCodeModels.json. Check provider, alias and effort overrides before updating the table:\n{}",
        differences.join("\n")
    );
}

/// The auto-compact window Claude Code reports for `model` with `limit_args`,
/// from its own `/context` command. The session is not saved. Panics when the
/// read reached the API, since `/context` is meant to be answered locally and
/// the caller would go on to make the same call for every model.
///
/// No `--strict-mcp-config`: with it Claude Code 2.1.358 reports 1,000,000 on
/// `auto` for a model whose turns use 400,000.
async fn claude_reported_window(model: &str, limit_args: [&str; 2]) -> Result<u64, String> {
    let scratch = tempfile::tempdir().unwrap();
    let session_id = Uuid::now_v7().to_string();
    let env_folder = home_dir().join(".claude/session-env").join(&session_id);
    let before = env_folder.symlink_metadata().map_err(|e| e.kind());
    assert!(
        matches!(before, Err(std::io::ErrorKind::NotFound)),
        "{} is not known to be absent before the read that would create it: {before:?}",
        env_folder.display()
    );
    let run = tokio::process::Command::new("claude")
        .args(["-p", "/context", "--no-session-persistence"])
        .args(["--session-id", &session_id])
        .args(["--output-format", "stream-json", "--verbose"])
        .args(["--model", model])
        .args(limit_args)
        // Connecting the account's connectors slows each read and changes no window.
        .env("ENABLE_CLAUDEAI_MCP_SERVERS", "false")
        .current_dir(scratch.path())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let finished = tokio::time::timeout(Duration::from_mins(1), run).await;
    remove_session_env(&env_folder);
    let output = finished
        .map_err(|_| "no answer in 60 seconds".to_owned())?
        .expect("claude must be on PATH");
    let records: Vec<serde_json::Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let api_ms = records
        .iter()
        .find(|record| record["type"] == "result")
        .and_then(|record| record["duration_api_ms"].as_u64());
    assert!(
        api_ms.is_none_or(|ms| ms == 0),
        "`/context` on {model} spent {api_ms:?} ms in the API instead of answering locally"
    );
    if !output.status.success() || api_ms.is_none() {
        return Err(format!(
            "{}, API time {api_ms:?}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    records
        .iter()
        .find_map(|record| record["context_usage"]["raw_max_tokens"].as_u64())
        .ok_or_else(|| "no window reported".to_owned())
}

/// Remove the folder a read left in the developer's Claude home. The caller
/// checked that it did not exist before the read. Leaves it when it is not a
/// real folder, or holds anything but the empty `starter` file Claude puts there.
fn remove_session_env(folder: &Path) {
    // Neither metadata call follows a link.
    if !folder.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder).and_then(Iterator::collect::<Result<Vec<_>, _>>)
    else {
        return;
    };
    let only_empty_starter = entries.iter().all(|entry| {
        entry.file_name() == "starter"
            && entry.metadata().is_ok_and(|m| m.is_file() && m.len() == 0)
    });
    if only_empty_starter {
        for entry in entries {
            std::fs::remove_file(entry.path()).ok();
        }
        std::fs::remove_dir(folder).ok();
    }
}

#[tokio::test]
#[ignore = "requires signed-in first-party Claude Code — run with: make test-live-claude"]
async fn live_claude_model_table_matches_the_cli_context_windows() {
    let table = model_list::claude_code().expect("claudeCodeModels.json parses");
    let mut differences = Vec::new();
    // One read at a time: Claude Code starts no faster when several start at once.
    for model in table.callable_models() {
        let id = model.value.as_str();
        let auto = json!({"modelSettings": {id: {"autoCompactWindow": "auto"}}}).to_string();
        for (field, expected, limit_args) in [
            (
                "auto_compaction_limit",
                table.auto_compaction_limit(Some(id)),
                ["--settings", auto.as_str()],
            ),
            // Above every model's window, so Claude Code reports the window.
            (
                "context_window",
                table.context_window(id),
                ["--autocompact", "2000000"],
            ),
        ] {
            let reported = claude_reported_window(id, limit_args).await;
            if reported != Ok(u64::from(expected.expect("a listed model has both"))) {
                differences.push(format!(
                    "{id} {field}: table {expected:?}, Claude Code {reported:?}"
                ));
            }
        }
    }
    assert!(
        differences.is_empty(),
        "claudeCodeModels.json differs from the windows Claude Code reports. Anthropic is still rolling Auto out by account and version, so check both before updating the table:\n{}",
        differences.join("\n")
    );
}

fn recorded_claude_catalog_json() -> serde_json::Value {
    serde_json::from_str(
        r#"{"models":[
            {"value":"opus","resolvedModel":"claude-opus-5-6","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},
            {"value":"fable[1m]","resolvedModel":"claude-fable-5-2","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},
            {"value":"sonnet","resolvedModel":"claude-sonnet-5-6","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},
            {"value":"haiku","resolvedModel":"claude-haiku-5-5","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},
            {"value":"claude-sonnet-4-6","resolvedModel":"claude-sonnet-4-6","supportsEffort":true,"supportedEffortLevels":["low","medium","high","max"]},
            {"value":"claude-haiku-4-5-20251001","resolvedModel":"claude-haiku-4-5-20251001"}
        ]}"#,
    )
    .unwrap()
}

fn recorded_claude_catalog() -> ClaudeCatalog {
    serde_json::from_value(recorded_claude_catalog_json()).unwrap()
}

#[test]
fn claude_catalog_compares_the_fable_alias_with_its_context_suffix() {
    let table = model_list::claude_code().unwrap();
    let mut cli = recorded_claude_catalog();
    assert!(claude_catalog_differences(table, &cli).is_empty());
    cli.models
        .iter_mut()
        .find(|model| model.value == "fable[1m]")
        .unwrap()
        .resolved_model = Some("claude-fable-5-1".to_owned());
    assert_eq!(
        claude_catalog_differences(table, &cli),
        ["fable[1m]: expected target \"claude-fable-5-2\", observed target \"claude-fable-5-1\""]
    );
}

#[test]
fn claude_catalog_requires_alias_rows_and_metadata() {
    let table = model_list::claude_code().unwrap();
    let mut cli = recorded_claude_catalog();
    cli.models.retain(|model| model.value != "haiku");
    cli.models
        .iter_mut()
        .find(|model| model.value == "opus")
        .unwrap()
        .resolved_model = None;
    cli.models
        .iter_mut()
        .find(|model| model.value == "sonnet")
        .unwrap()
        .supported_effort_levels = None;

    let differences = claude_catalog_differences(table, &cli);
    assert_eq!(differences.len(), 3, "{differences:?}");
    assert!(
        differences
            .iter()
            .any(|line| line == "haiku: expected target \"claude-haiku-5-5\", observed no row")
    );
    assert!(
        differences.iter().any(|line| line
            == "opus: expected target \"claude-opus-5-6\", observed target \"<missing>\"")
    );
    assert!(
        differences
            .iter()
            .any(|line| line.starts_with("sonnet ") && line.ends_with("levels None"))
    );
}

#[test]
fn claude_catalog_reports_effort_drift_for_returned_pins() {
    let table = model_list::claude_code().unwrap();
    let mut cli = recorded_claude_catalog();
    cli.models
        .iter_mut()
        .find(|model| model.value == "claude-sonnet-4-6")
        .unwrap()
        .supported_effort_levels
        .as_mut()
        .unwrap()
        .insert("xhigh".to_owned());
    let differences = claude_catalog_differences(table, &cli);
    assert_eq!(differences.len(), 1, "{differences:?}");
    assert!(
        differences[0].starts_with("claude-sonnet-4-6 ") && differences[0].contains("xhigh"),
        "{differences:?}"
    );
}

#[test]
fn claude_catalog_rejects_either_haiku_effort_signal_from_json() {
    let table = model_list::claude_code().unwrap();
    for (field, value, diagnostic) in [
        (
            "supportsEffort",
            json!(true),
            "observed supportsEffort=Some(true) and levels None",
        ),
        (
            "supportedEffortLevels",
            json!(["low"]),
            "observed supportsEffort=None and levels Some({\"low\"})",
        ),
    ] {
        let mut wire = recorded_claude_catalog_json();
        let haiku = wire["models"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|model| model["value"] == "claude-haiku-4-5-20251001")
            .unwrap();
        haiku[field] = value;
        let cli = serde_json::from_value(wire).unwrap();
        let differences = claude_catalog_differences(table, &cli);
        assert_eq!(differences.len(), 1, "{field}: {differences:?}");
        assert!(
            differences[0].starts_with("claude-haiku-4-5-20251001 ")
                && differences[0].ends_with(diagnostic),
            "{field}: {differences:?}"
        );
    }
}

#[derive(Deserialize)]
struct CodexCatalog {
    models: Vec<CodexCatalogModel>,
}

#[derive(Deserialize)]
struct CodexCatalogModel {
    slug: String,
    visibility: String,
    supported_reasoning_levels: Vec<CodexCatalogEffort>,
    // Optional, so a model outside the public list that lacks one still parses.
    context_window: Option<u64>,
    max_context_window: Option<u64>,
    effective_context_window_percent: Option<u64>,
}

impl CodexCatalogModel {
    /// The part of a raw window Codex uses, which is what it records on a turn.
    fn usable(&self, raw_window: Option<u64>) -> Option<u64> {
        Some(raw_window? * self.effective_context_window_percent? / 100)
    }
}

#[derive(Deserialize)]
struct CodexCatalogEffort {
    effort: String,
}

#[test]
#[ignore = "requires codex signed in and network for catalog refresh — run with: make test-live-codex"]
fn live_codex_model_table_matches_the_cli_model_list() {
    let output = Command::new("codex")
        .args(["debug", "models"])
        .stdin(Stdio::null())
        .output()
        .expect("codex must be on PATH");
    assert!(
        output.status.success(),
        "codex debug models failed ({}). Confirm Codex is signed in.",
        output.status
    );
    let catalog: CodexCatalog = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "codex debug models returned unexpected JSON ({:?}, line {}, column {}).",
            error.classify(),
            error.line(),
            error.column()
        )
    });
    let cli: BTreeMap<_, BTreeSet<_>> = catalog
        .models
        .iter()
        .filter(|model| model.visibility == "list")
        .map(|model| {
            let levels = model
                .supported_reasoning_levels
                .iter()
                .map(|level| level.effort.as_str())
                .collect();
            (model.slug.as_str(), levels)
        })
        .collect();
    let table: BTreeMap<_, BTreeSet<_>> = model_list::codex()
        .expect("codexModels.json parses")
        .callable_models()
        .map(|model| {
            let efforts = model
                .efforts
                .as_deref()
                .expect("Codex model has effort levels");
            (
                model.value.as_str(),
                efforts.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    let models: BTreeSet<_> = cli.keys().chain(table.keys()).copied().collect();
    let differences: Vec<_> = models
        .into_iter()
        .filter_map(|id| {
            let (expected, listed) = (table.get(id), cli.get(id));
            (expected != listed).then(|| format!("{id}: table {expected:?}, Codex {listed:?}"))
        })
        .collect();
    assert!(
        differences.is_empty(),
        "codexModels.json differs from the public catalog (None means the model is missing). Check the CLI version and signed-in account before updating §3.4 of harness-behavior.md:\n{}",
        differences.join("\n")
    );

    let table = model_list::codex().unwrap();
    let mut windows = Vec::new();
    for model in catalog.models.iter().filter(|m| m.visibility == "list") {
        let id = model.slug.as_str();
        let mut compare = |what: String, table: Option<u32>, codex: Option<u64>| {
            if table.map(u64::from) != codex {
                windows.push(format!("{id} {what}: table {table:?}, Codex {codex:?}"));
            }
        };
        compare(
            "auto_compaction_limit".to_owned(),
            table.auto_compaction_limit(Some(id)),
            model.usable(model.context_window),
        );
        compare(
            "context_window".to_owned(),
            table.context_window(id),
            model.usable(model.max_context_window),
        );
        for limit in &table.compaction_limits {
            let raw = limit.model_context_window.expect("a Codex size has one");
            compare(
                format!("{} tokens", limit.value),
                Some(limit.tokens),
                model.usable(Some(raw.into())),
            );
        }
    }
    assert!(
        windows.is_empty(),
        "codexModels.json's windows differ from the public catalog. Check the CLI version and signed-in account before updating §3.3 of harness-behavior.md:\n{}",
        windows.join("\n")
    );
}

/// The per-turn `(model, effort)` from the (single) `TurnEnd` in an event stream.
fn turn_end_model_effort(events: &[AdapterEvent]) -> Option<(Option<String>, Option<String>)> {
    events.iter().find_map(|e| match e {
        AdapterEvent::TurnEnd { model, effort, .. } => Some((model.clone(), effort.clone())),
        _ => None,
    })
}

/// The `first_message_id` (the live-emitted `hydration_key`) from the `TurnEnd`.
fn turn_end_first_message_id(events: &[AdapterEvent]) -> Option<String> {
    events.iter().find_map(|e| match e {
        AdapterEvent::TurnEnd {
            first_message_id, ..
        } => first_message_id.clone(),
        _ => None,
    })
}

/// The `hydration_key` of every hydrated agent turn that has one, in order.
fn agent_hydration_keys(t: &switchboard_harness::LoadedTranscript) -> Vec<String> {
    t.turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::Agent { hydration_key, .. } => hydration_key.clone(),
            _ => None,
        })
        .collect()
}

/// Per-turn `model` of every hydrated agent turn, in order.
fn hydrated_turn_models(t: &switchboard_harness::LoadedTranscript) -> Vec<Option<String>> {
    t.turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::Agent { model, .. } => Some(model.clone()),
            _ => None,
        })
        .collect()
}

fn home_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("HOME").expect("HOME set"))
}

fn live_agent() -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "live-test-agent".to_owned(),
        harness: HarnessKind::ClaudeCode,
        session_locator: Some(SessionLocator::Uuid(Uuid::now_v7())),
        created_at: chrono::Utc::now(),
    }
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_background_agent_completes_as_one_turn() {
    // Drift guard for the background-agent dispatch grammar (probed at
    // 2.1.198): one `claude -p` process runs N+1 internal init→result cycles,
    // and the adapter must present them as ONE turn — a single Completed
    // terminal after ALL cycles' text. If Anthropic changes the cycle
    // grammar (result timing, task-event vocabulary, exit behavior), this
    // catches it before it ships. Cost note: deliberately above the
    // one-word-reply discipline (~$0.10–0.20/run — it must genuinely run a
    // background sub-agent); the fixture-driven `background-agent*` tests
    // are the free, hermetic coverage the default suite runs instead.
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Use your Agent tool to launch exactly ONE subagent with run_in_background set to \
             true, whose prompt is: Reply with the single word ack. Immediately after launching \
             it, output the single word: waiting. Do not poll it. When the background task \
             completion notification arrives, output the single word: done. Keep every response \
             minimal.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");

    let events: Vec<AdapterEvent> = stream.collect().await;

    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(
        terminals.len(),
        1,
        "one dispatch = one terminal, regardless of internal cycles"
    );
    assert!(
        matches!(
            terminals[0],
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed), got: {:?}",
        terminals[0]
    );

    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        text.contains("waiting") && text.contains("done"),
        "both cycles' text must stream (pre- and post-notification), got: {text:?}"
    );
    assert!(
        matches!(events.last(), Some(AdapterEvent::TurnEnd { .. })),
        "the terminal arrives after all content"
    );

    // Reporting a background sub-agent as work running apart from the agent
    // rests on this, observed at 2.1.198: its task names the Agent call that
    // launched it, and that call closes (the launch returns at once) before
    // the task ends, inside the turn.
    let agent_call = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::ToolStarted {
                tool_use_id, name, ..
            } if name == "Agent" => Some(tool_use_id.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no Agent call launched the sub-agent; events: {events:?}"));
    let task = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::TaskStarted {
                task_id,
                tool_use_id,
                ..
            } if tool_use_id.as_deref() == Some(agent_call.as_str()) => Some(task_id.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no task names the Agent call {agent_call}; events: {events:?}"));
    let call_closed = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::ToolCompleted { tool_use_id, .. } if *tool_use_id == agent_call))
        .unwrap_or_else(|| panic!("the Agent call {agent_call} never closed; events: {events:?}"));
    let task_ended = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::TaskEnded { task_id, .. } if *task_id == task))
        .unwrap_or_else(|| panic!("task {task} never ended; events: {events:?}"));
    assert!(
        call_closed < task_ended,
        "a background launch closes its call before its task ends: call closed at event \
         {call_closed}, task ended at event {task_ended}; events: {events:?}"
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_basic_turn_completes() {
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Reply with only the number 4 and nothing else.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");

    let events: Vec<AdapterEvent> = stream.collect().await;

    let text: String = events
        .iter()
        .filter_map(|e| {
            if let AdapterEvent::ContentChunk { text, .. } = e {
                Some(text.clone())
            } else {
                None
            }
        })
        .collect();

    assert!(
        text.contains('4'),
        "expected '4' in response text, got: {text:?}"
    );

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("should have a terminal TurnEnd");

    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed), got: {terminal:?}"
    );

    // Drift detection for promoted events — symmetric with the Codex
    // live test's enrichment assertions. Claude emits `SessionMeta` from
    // its `system/init` stream event on every dispatch; the wire-format
    // contract says `model`, `harness_version`, and `tools` are populated.
    // `TurnEnd.usage.context_window` comes from `result.modelUsage.<model>.contextWindow`.
    // If Anthropic's CLI ever silently drops or renames these fields, this
    // test catches it before it ships to users (fixture-based tests would
    // keep passing against the old recorded shape).
    let session_meta = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::SessionMeta { .. }))
        .expect("Claude must emit SessionMeta from system/init on every dispatch");
    match session_meta {
        AdapterEvent::SessionMeta {
            model,
            harness_version,
            inventory,
            ..
        } => {
            assert!(!model.is_empty(), "SessionMeta.model must be non-empty");
            assert!(
                !harness_version.is_empty(),
                "SessionMeta.harness_version must be non-empty"
            );
            assert!(
                inventory.tools.as_ref().is_some_and(|t| !t.is_empty()),
                "SessionMeta.inventory.tools must list at least Claude's builtin tools"
            );
        }
        _ => unreachable!(),
    }
    match terminal {
        AdapterEvent::TurnEnd { usage: Some(u), .. } => {
            assert!(
                u.context_window.is_some(),
                "TurnEnd.usage.context_window must be populated from result.modelUsage (got None)"
            );
        }
        _ => panic!("expected TurnEnd with Some(usage), got: {terminal:?}"),
    }

    // Rate-limit drift detection. Claude emits a
    // `rate_limit_event` on every normal turn; our parser lifts it to a
    // `StreamOnly` `RateLimitEvent` (persisted to the metadata sidecar for
    // restart continuity) whose `info` carries the fields the Sidebar's
    // rate-limit window line reads: `resetsAt` (epoch seconds) and
    // `rateLimitType` (the window-label source). A fixture-based test keeps
    // passing if Anthropic renames or drops these; this catches it live.
    // (We can't assert `isUsingOverage` — that appears only once the 5-hour
    // window is exhausted, which a tiny live prompt won't trigger.)
    let rate_limit = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::RateLimitEvent { .. }))
        .expect("Claude must emit a rate_limit_event on a normal turn");
    match rate_limit {
        AdapterEvent::RateLimitEvent { info, source, .. } => {
            assert_eq!(
                *source,
                RateLimitSource::StreamOnly,
                "Claude rate-limit has no session-file equivalent → must be StreamOnly (persisted)"
            );
            assert!(
                info.get("resetsAt")
                    .and_then(serde_json::Value::as_i64)
                    .is_some(),
                "rate_limit_info.resetsAt must be an epoch number (Sidebar window reset reads it): {info}"
            );
            assert!(
                info.get("rateLimitType")
                    .and_then(serde_json::Value::as_str)
                    .is_some(),
                "rate_limit_info.rateLimitType must be a string (Sidebar window label derives from it): {info}"
            );
        }
        _ => unreachable!(),
    }
}

/// Live-matched-key drift guard: the dedup identity the live
/// `TurnEnd` carries — `first_message_id`, surfaced to the frontend as
/// `hydration_key` — must equal the `hydration_key` the session-file parser
/// reconstructs for the same turn. That equality is exactly what makes Claude
/// "live-matched" and lets the whole-file refresh dedup a turn that streamed
/// live against its on-disk copy. A CLI bump that diverged the streamed first
/// `message.id` from the on-disk one would silently break that dedup (re-read
/// would duplicate the turn); this catches it before users do.
///
/// Note: the "ack" prompt yields a single-message turn, where the first and
/// final assistant `message.id` coincide — so this also incidentally exercises
/// `stable_message_id` parity. The first/final *distinction* is pinned by the
/// hermetic `tool_use_turn_anchors_keys_first_and_final` tests.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_hydration_key_matches_live_turn_end() {
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let Some(SessionLocator::Uuid(session_id)) = agent.session_locator else {
        unreachable!("live claude agent has a uuid locator")
    };
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Reply with only the word ack and nothing else.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let live_key = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::TurnEnd {
                first_message_id, ..
            } => Some(first_message_id.clone()),
            _ => None,
        })
        .expect("a terminal TurnEnd")
        .expect("Claude's TurnEnd must carry a first_message_id (the live-matched dedup key)");

    let loaded = load_claude_transcript(&home_dir(), Path::new("/tmp"), session_id, agent.id)
        .expect("loading the just-written session file should succeed");
    let disk_key = loaded
        .turns
        .iter()
        .find_map(|t| match t {
            Turn::Agent { hydration_key, .. } => hydration_key.clone(),
            _ => None,
        })
        .expect("the hydrated agent turn must carry a hydration_key");

    assert_eq!(
        live_key, disk_key,
        "the live TurnEnd's first-message id must equal the parser's reconstructed hydration_key"
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_dispatched_prompt_classified_sdk() {
    // The transcript-merge dedup keys on Claude writing `promptSource:"sdk"` for
    // a Switchboard (SDK) dispatch, which the parser classifies as
    // `UserPromptSource::Sdk`. If a CLI version renames/drops the field the
    // parser falls back to `Unknown` and the merge silently reverts to the
    // fragile count-based path — this catches that drift before it ships.
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let Some(SessionLocator::Uuid(session_id)) = agent.session_locator else {
        unreachable!("live claude agent has a uuid locator")
    };
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Reply with only the word ack and nothing else.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let _events: Vec<AdapterEvent> = stream.collect().await;

    let loaded = load_claude_transcript(&home_dir(), Path::new("/tmp"), session_id, agent.id)
        .expect("loading the just-written session file should succeed");
    let source = loaded
        .turns
        .iter()
        .find_map(|t| match t {
            Turn::User { source, .. } => Some(*source),
            _ => None,
        })
        .expect("the dispatched prompt must appear as a user turn");
    assert_eq!(
        source,
        UserPromptSource::Sdk,
        "an SDK dispatch must write promptSource:\"sdk\" (parsed as Sdk); a fallback to Unknown means the field drifted"
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_dispatched_prompt_never_carries_is_meta() {
    // `is_meta_continuation` (session_file.rs) rests on the invariant that a
    // genuinely dispatched prompt never carries `isMeta:true` — if a CLI
    // version stamped it on a real prompt, the parser would silently drop the
    // prompt and merge the following turn backward into the previous one.
    // Reads the raw session-file record for the dispatched prompt to catch
    // that drift, mirroring the `promptSource:"sdk"` guard above.
    const PROMPT: &str = "Reply with only the word ack and nothing else.";
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let Some(SessionLocator::Uuid(session_id)) = agent.session_locator else {
        unreachable!("live claude agent has a uuid locator")
    };
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            PROMPT,
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let _events: Vec<AdapterEvent> = stream.collect().await;

    let cwd = Path::new("/tmp").canonicalize().expect("canonicalize /tmp");
    let path = claude_session_file_path(&home_dir(), &cwd, &session_id);
    let content = std::fs::read_to_string(&path).expect("session file readable");
    let prompt_record = content
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|r| {
            r.get("type").and_then(serde_json::Value::as_str) == Some("user")
                && r.get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(serde_json::Value::as_str)
                    == Some(PROMPT)
        })
        .expect("the dispatched prompt must appear as a raw user record");
    assert_ne!(
        prompt_record
            .get("isMeta")
            .and_then(serde_json::Value::as_bool),
        Some(true),
        "a dispatched prompt carrying isMeta would be dropped as a mid-turn continuation — the is_meta_continuation invariant drifted"
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_rate_limit_precedes_result() {
    // Per-turn cost/overage stamping depends on the Claude parser seeing
    // the turn's `rate_limit_event` (which carries `isUsingOverage`) BEFORE the
    // terminal event: the `ParserState` overage stash is set when the
    // rate-limit is parsed and read when the `TurnEnd` is built. If a CLI bump
    // ever reordered or dropped the rate-limit, an overage turn would render
    // with no cost and no marker — silent under-reporting on the money path,
    // the worst failure direction for this feature. Fixture tests can't catch
    // that drift (they replay the assumed order); this pins the ordering +
    // presence invariant against the live CLI.
    //
    // The `isUsingOverage == true` branch itself is NOT live-coverable — we
    // can't force overage on demand — so that residual risk is accepted
    // knowingly; this guards the ordering/presence the stamp rests on.
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Reply with only the word ack.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let rate_limit_idx = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::RateLimitEvent { .. }))
        .expect("Claude must emit a rate_limit_event every turn (the overage stash depends on it)");
    let turn_end_idx = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("should have a terminal TurnEnd");
    assert!(
        rate_limit_idx < turn_end_idx,
        "rate_limit_event must precede the terminal TurnEnd so the parser's overage stash is set \
         before the turn is stamped; got rate_limit at {rate_limit_idx}, TurnEnd at {turn_end_idx}"
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_rate_limit_carries_unified_windows() {
    // The agent card draws a meter per usage window from `unifiedWindows`, a
    // field that appears in no published Claude Code documentation — it was
    // found by probing 2.1.274. A fixture test replays the shape we recorded
    // and would keep passing forever after the CLI stopped sending it; only a
    // live test notices. If this fails, the card silently degrades to the
    // no-percentage fallback (a bare reset line) and nobody finds out from the
    // offline suite.
    //
    // Shape, not values: `utilization` is whatever the account has spent. The
    // per-model window (`seven_day_overage_included`) is deliberately NOT
    // asserted — it arrives only on turns run against a server-side allowlist
    // of models, so its presence is plan- and model-dependent and would make
    // this test fail for reasons that aren't drift.
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Reply with only the word ack.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let payloads: Vec<&serde_json::Value> = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::RateLimitEvent { info, .. } => Some(info),
            _ => None,
        })
        .collect();
    assert!(
        !payloads.is_empty(),
        "Claude must emit a rate_limit_event every turn"
    );

    // The **last** payload, not the first: the reducer overwrites
    // `last_rate_limit` on every event, so the last one is what the card draws
    // and what the sidecar persists. A turn can emit more than one (the second
    // carries the threshold warning plus a superset of windows), and a release
    // that sent good windows first and degraded ones second would leave the
    // card on its no-percentage fallback while a first-match assertion still
    // passed.
    assert_unified_windows(payloads[payloads.len() - 1]);
}

/// Asserts the shape the usage meters read from one `rate_limit_event` payload.
/// `five_hour` is optional because the server omits it for plans with no 5-hour
/// limit, but a payload whose `rateLimitType` names it must carry it.
fn assert_unified_windows(info: &serde_json::Value) {
    let unified = info
        .get("unifiedWindows")
        .and_then(serde_json::Value::as_object)
        .expect(
            "rate_limit_event must carry a `unifiedWindows` object — the per-window usage meters \
             read it, and without it the card falls back to a reset line with no percentage",
        );
    let names_five_hour = info
        .get("rateLimitType")
        .and_then(serde_json::Value::as_str)
        == Some("five_hour");

    for (key, required) in [("seven_day", true), ("five_hour", names_five_hour)] {
        let Some(window) = unified.get(key) else {
            assert!(!required, "`unifiedWindows` must carry a `{key}` object");
            continue;
        };
        let window = window
            .as_object()
            .unwrap_or_else(|| panic!("`unifiedWindows.{key}` must be an object"));
        let utilization = window
            .get("utilization")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or_else(|| panic!("`{key}.utilization` must be a number"));
        assert!(
            (0.0..=1.0).contains(&utilization),
            "`{key}.utilization` must be a 0-1 fraction used, got {utilization} — the meter reads \
             it as a fraction and would render a wrong percentage if this became 0-100"
        );
        // `is_number`, not `as_i64`: the frontend gate is `typeof === "number"`,
        // so a release that started sending a float would still render. A
        // stricter assertion here would fail for a shape the card handles.
        assert!(
            window
                .get("resetsAt")
                .is_some_and(serde_json::Value::is_number),
            "`{key}.resetsAt` must be a number (unix seconds) — the window is dropped without it"
        );
    }
}

#[test]
fn unified_windows_check_accepts_a_payload_without_five_hour_that_does_not_name_it() {
    assert_unified_windows(&json!({
        "rateLimitType": "seven_day",
        "unifiedWindows": { "seven_day": { "utilization": 0.15, "resetsAt": 1_794_754_800 } },
    }));
}

#[test]
fn unified_windows_check_accepts_five_hour_when_named_and_present() {
    assert_unified_windows(&json!({
        "rateLimitType": "five_hour",
        "unifiedWindows": {
            "five_hour": { "utilization": 0.4, "resetsAt": 1_794_200_000 },
            "seven_day": { "utilization": 0.15, "resetsAt": 1_794_754_800 },
        },
    }));
}

#[test]
#[should_panic(expected = "must carry a `five_hour` object")]
fn unified_windows_check_requires_five_hour_when_rate_limit_type_names_it() {
    assert_unified_windows(&json!({
        "rateLimitType": "five_hour",
        "unifiedWindows": { "seven_day": { "utilization": 0.15, "resetsAt": 1_794_754_800 } },
    }));
}

#[test]
#[should_panic(expected = "`five_hour.utilization` must be a 0-1 fraction")]
fn unified_windows_check_validates_an_unnamed_five_hour_when_present() {
    assert_unified_windows(&json!({
        "rateLimitType": "seven_day",
        "unifiedWindows": {
            "five_hour": { "utilization": 40, "resetsAt": 1_794_200_000 },
            "seven_day": { "utilization": 0.15, "resetsAt": 1_794_754_800 },
        },
    }));
}

#[test]
#[should_panic(expected = "must carry a `seven_day` object")]
fn unified_windows_check_requires_seven_day() {
    assert_unified_windows(&json!({
        "rateLimitType": "five_hour",
        "unifiedWindows": { "five_hour": { "utilization": 0.4, "resetsAt": 1_794_200_000 } },
    }));
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_session_meta_carries_inventory() {
    // The Environment row reads eight `system/init` keys that appear in no
    // published Claude Code documentation — `agents`, `plugins`,
    // `memory_paths`, `slash_commands`, and `source` on an MCP entry were all
    // found by probing 2.1.274. A fixture replays the shape we recorded and
    // would keep passing forever after the CLI renamed or dropped any of them;
    // only a live test notices.
    //
    // The failure mode this guards is quiet: a dropped key reads as `None`,
    // which means "the harness did not report it" and clean-hides the
    // section. The card would simply stop showing the agent's plugins, and
    // the offline suite would stay green.
    //
    // **Shape and presence, never counts or names** — every value here is
    // account-specific (a developer with no plugins installed is not drift).
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Reply with only the word ack.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let inventory = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::SessionMeta { inventory, .. } => Some(inventory),
            _ => None,
        })
        .expect("Claude must emit SessionMeta from system/init on every dispatch");

    for (key, reported) in [
        ("agents", inventory.agents.is_some()),
        ("plugins", inventory.plugins.is_some()),
        ("memory_paths", inventory.memory_paths.is_some()),
        ("slash_commands", inventory.slash_commands.is_some()),
        ("skills", inventory.skills.is_some()),
        ("tools", inventory.tools.is_some()),
    ] {
        assert!(
            reported,
            "`system/init` must still carry `{key}` — absent means the card silently stops \
             rendering that section, with nothing in the offline suite to notice"
        );
    }

    // A plugin renders as "name @ version", so a version that stopped
    // arriving would degrade the row to a bare name. Asserted only when the
    // account has a plugin at all.
    if let Some(plugin) = inventory.plugins.as_deref().and_then(<[_]>::first) {
        assert!(
            !plugin.name.is_empty(),
            "a plugin entry must carry a non-empty `name`"
        );
        assert!(
            plugin.version.is_some(),
            "a plugin entry must still carry `version` — the row renders `name @ version`"
        );
    }

    // `source` is per-entry and undocumented; the row shows it beside the
    // server name. Asserted on at least one entry rather than all, since
    // nothing says every scope reports it.
    let servers = inventory
        .mcp_servers
        .as_deref()
        .expect("`system/init` must still carry `mcp_servers`");
    if !servers.is_empty() {
        assert!(
            servers.iter().any(|s| s.source.is_some()),
            "at least one MCP entry must still carry `source`: {servers:?}"
        );
        assert!(
            servers.iter().all(|s| !s.status.is_empty()),
            "every MCP entry must carry a `status` — the status dot and the needs-auth count in \
             the collapsed line both read it: {servers:?}"
        );
    }

    // `memory_paths` is a **map** of kind → path, not a list. If it ever
    // became an array the parser's `as_object` read would yield `None` and
    // the Memory section would vanish; the presence assertion above already
    // covers that, and this pins that the values are paths rather than, say,
    // objects.
    if let Some(path) = inventory.memory_paths.as_deref().and_then(<[_]>::first) {
        assert!(
            path.starts_with('/'),
            "`memory_paths` values must be absolute paths, got {path:?}"
        );
    }
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_thinking_emits_liveness() {
    // While the model reasons, the CLI streams `thinking_delta` /
    // `signature_delta`. On a redacting model the thinking text is empty and
    // the adapter surfaces `Liveness`; on a non-redacting model it surfaces a
    // `Thinking` `ContentChunk`. Either keeps the frontend heartbeat from
    // falsely failing a long thinking turn. If a CLI bump stops streaming
    // during thinking, this test catches it (the fixture test proves the
    // parser maps the delta; this proves the delta still arrives live).
    //
    // As of Sonnet 5, every first-party Claude model redacts thinking in `-p`
    // (Opus 4.8 / Fable 5 / Sonnet 5 — signature only, empty text; see
    // harness-behavior.md §3.2), so today this only exercises the `Liveness`
    // branch. The assertion stays branch-agnostic so it survives a future
    // server-flag flip back to un-redacted reasoning.
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            // A genuine multi-step word problem with a one-token answer. Trivial
            // prompts (e.g. "reply with 4") no longer engage thinking on current
            // Opus/Sonnet even with `ultrathink`, so the prompt must require real
            // reasoning to reliably produce a thinking block.
            "ultrathink. A farmer has 17 sheep; all but 9 run away. He then buys \
             twice as many as he has left, then sells 5. Reason step by step, then \
             reply with only the final number.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");

    let events: Vec<AdapterEvent> = stream.collect().await;

    // A thinking block must produce a sign of life that re-arms the heartbeat:
    // either `Liveness` (a redacting model, the current case for every
    // first-party model) or `ContentChunk { Thinking }` (a non-redacting model).
    // Both are product-correct — assert the behavior, not which variant
    // arrives, so the per-model redaction split doesn't read as a regression.
    let sign_of_life = events.iter().any(|e| {
        matches!(e, AdapterEvent::Liveness { turn_id: t } if *t == turn_id)
            || matches!(
                e,
                AdapterEvent::ContentChunk { turn_id: t, kind: ContentKind::Thinking, .. }
                    if *t == turn_id
            )
    });
    assert!(
        sign_of_life,
        "expected a thinking sign-of-life (Liveness or Thinking ContentChunk), got none; events: {events:?}"
    );

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("should have a terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed), got: {terminal:?}"
    );
}

/// The `model` of the first `SessionMeta` in an event stream, if any.
fn session_meta_model(events: &[AdapterEvent]) -> Option<String> {
    events.iter().find_map(|e| match e {
        AdapterEvent::SessionMeta { model, .. } => Some(model.clone()),
        _ => None,
    })
}

/// The `mcp_servers` names of the first `SessionMeta` in an event stream.
fn session_meta_mcp_names(events: &[AdapterEvent]) -> Vec<String> {
    events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::SessionMeta { inventory, .. } => Some(
                inventory
                    .mcp_servers
                    .iter()
                    .flatten()
                    .map(|s| s.name.clone())
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_chrome_flag_toggles_browser_tools() {
    // `--chrome` / `--no-chrome` still mean what we think to the installed CLI.
    // This is the contract Switchboard's browser-access preference rests on, and
    // it is exactly the kind of thing a CLI release can rename or drop.
    //
    // **One agent, three turns.** Turn 1 creates the session; turns 2 and 3
    // `--resume` it. That is deliberate: every turn after an agent's first is a
    // resume, so a CLI that latched the browser capability at session creation
    // and ignored the flag thereafter would break the feature's headline
    // behavior — flip the toggle, the agent's next message honors it — while a
    // fresh-session-only test stayed green.
    //
    // Deliberately asserts only that the flag is *honored*. It does NOT require
    // Chrome to be running, the extension to be installed, or a browser to be
    // paired: with the extension removed the server still loads and still
    // reports itself connected (that status describes the local MCP server
    // process, not the browser). So this runs on any machine with a logged-in
    // `claude`, and stays about the flag rather than about someone's browser.
    // See docs/research/claude-chrome-extension.md.
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let prompt = "Reply with the single word 'ack'.";

    let chrome_servers = |events: &[AdapterEvent]| -> bool {
        session_meta_mcp_names(events)
            .iter()
            .any(|n| n == "claude-in-chrome")
    };

    let dispatch = |chrome: bool| {
        let adapter = &adapter;
        let agent = &agent;
        async move {
            let stream = adapter
                .dispatch(
                    agent,
                    Path::new("/tmp"),
                    prompt,
                    Uuid::now_v7(),
                    DispatchOptions {
                        chrome_integration: chrome,
                        ..DispatchOptions::default()
                    },
                )
                .await
                .expect("dispatch should succeed with real claude");
            stream.collect::<Vec<AdapterEvent>>().await
        }
    };

    // Turn 1 — creates the session (`--session-id`), browser tools off.
    let first = dispatch(false).await;
    assert!(
        !chrome_servers(&first),
        "--no-chrome must not attach the browser server; got {:?}",
        session_meta_mcp_names(&first)
    );

    // Turn 2 — RESUMES that session with the flag flipped on.
    let on = dispatch(true).await;
    assert!(
        chrome_servers(&on),
        "--chrome must attach claude-in-chrome on a RESUMED session; got {:?}",
        session_meta_mcp_names(&on)
    );
    let tools = on
        .iter()
        .find_map(|e| match e {
            AdapterEvent::SessionMeta { inventory, .. } => inventory.tools.clone(),
            _ => None,
        })
        .unwrap_or_default();
    assert!(
        tools.iter().any(|t| t.contains("claude-in-chrome")),
        "--chrome must expose browser tools on resume; got {tools:?}"
    );

    // Turn 3 — resumes again with it back off, so the capability is provably
    // not latched on for the rest of the session once granted.
    let off = dispatch(false).await;
    assert!(
        !chrome_servers(&off),
        "--no-chrome must remove browser tools again on a RESUMED session; got {:?}",
        session_meta_mcp_names(&off)
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_model_and_effort_dispatch() {
    // The selected model surfaces in `SessionMeta` (proving `--model` took
    // effect end-to-end), and the dispatched effort is stamped on the terminal.
    // Claude's live stream carries no effort of its own (verified @ 2.1.241), so
    // the stamp is the adapter echoing what it passed — that is what lets the
    // live footer match the reopened one. The disk half is covered by
    // `live_claude_session_file_effort_matches_the_dispatched_level`.
    let adapter = ClaudeCodeAdapter::new();
    let mut agent = live_agent();
    agent.model = Some("sonnet".to_owned());
    agent.effort = Some("low".to_owned());
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Reply with only the number 4 and nothing else.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let model = session_meta_model(&events).expect("Claude emits SessionMeta with model");
    assert!(
        model.contains("sonnet"),
        "selected `--model sonnet` must surface in SessionMeta.model; got {model:?}"
    );
    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "dispatch with model+effort must complete; got {terminal:?}"
    );
    let AdapterEvent::TurnEnd { effort, .. } = terminal else {
        unreachable!("matched TurnEnd above")
    };
    assert_eq!(
        effort.as_deref(),
        Some("low"),
        "the dispatched --effort must be stamped on the live terminal"
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_session_file_effort_matches_the_dispatched_level() {
    // Drift guard for the 2.1.212 contract AND for the live-stamp gate that
    // rests on it. Claude writes a **top-level** `effort` on each assistant
    // record (not under `message`, unlike the model) — but only for models that
    // have a reasoning-effort axis. Both halves are asserted per model here,
    // because both are upstream behavior a fixture cannot detect:
    //
    //   - an effort-recording family that stopped recording would strand the
    //     reopen path while the live stamp kept claiming a level;
    //   - Haiku 4.5 *starting* to record would mean the gate is needlessly
    //     withholding a level we could show.
    //
    // It is also the staleness tripwire for the gate's exact-id allowlist: when
    // an alias moves to a new generation the new id is not listed, the live echo
    // stops, and the live-vs-disk assertion below fails — telling us to probe
    // the new id rather than letting it echo unverified.
    //
    // Either drift is silent offline, which is what let the ungated stamp ship.
    // Every alias the gate echoes for, plus one model it withholds for. Covering
    // only a subset would leave an upstream change to an uncovered family
    // silently recreating the bug this gate exists to prevent. No alias points
    // at a no-axis model since `haiku` moved to Haiku 5.5 (2.1.293), so the
    // withheld case pins Haiku 4.5 by its full id, which is still selectable.
    //
    // Fable is sent `max`, the other recording families `low`: a boolean gate
    // cannot see a model that records a *clamped* level for an upper effort
    // (Opus 5 does exactly that with thinking disabled — §3.4/§6), so the
    // family whose upper bound has only ever been hand-probed carries the
    // upper-bound check here. Its output stays a single token, so the extra
    // reasoning costs cents per run, not dollars.
    for (model, sent, expected) in [
        ("opus", "low", Some("low")),
        ("sonnet", "low", Some("low")),
        ("fable", "max", Some("max")),
        ("haiku", "low", Some("low")),
        ("claude-haiku-4-5", "low", None),
    ] {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let adapter = ClaudeCodeAdapter::new();
        let mut agent = live_agent();
        agent.model = Some(model.to_owned());
        agent.effort = Some(sent.to_owned());

        let stream = adapter
            .dispatch(
                &agent,
                tmp.path(),
                "Reply with only the number 4 and nothing else.",
                Uuid::now_v7(),
                DispatchOptions::default(),
            )
            .await
            .expect("dispatch should succeed with real claude");
        let events: Vec<AdapterEvent> = stream.collect().await;

        let locator = match agent.session_locator {
            Some(SessionLocator::Uuid(id)) => id,
            other => panic!("expected a uuid locator, got {other:?}"),
        };
        let transcript = load_claude_transcript(&home_dir(), tmp.path(), locator, agent.id)
            .expect("load_claude_transcript must succeed");
        let disk: Vec<Option<String>> = transcript
            .turns
            .iter()
            .filter_map(|t| match t {
                switchboard_harness::Turn::Agent { effort, .. } => Some(effort.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            disk,
            vec![expected.map(str::to_owned)],
            "--model {model} --effort {sent}: unexpected on-disk effort"
        );

        // The live stamp must agree with what the file records — that agreement
        // is the entire justification for echoing a dispatched value at all.
        let terminal = events
            .iter()
            .find_map(|e| match e {
                AdapterEvent::TurnEnd { effort, .. } => Some(effort.clone()),
                _ => None,
            })
            .expect("terminal TurnEnd");
        assert_eq!(
            terminal,
            expected.map(str::to_owned),
            "--model {model}: live stamp must match the on-disk record"
        );
    }
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_sonnet_thinking_is_redacted() {
    // Pins the current reality: Sonnet (5) redacts extended thinking in `-p`
    // mode — the block streams (signature only, empty text) so the adapter
    // surfaces `Liveness`, but no un-redacted `Thinking` prose. As of Sonnet 5,
    // every first-party Claude model redacts (Opus 4.8 / Fable 5 / Sonnet 5);
    // Sonnet 4.6 was the lone exception and its alias now points to Sonnet 5
    // (`harness-behavior.md` §3.2/§7.1). This is the drift guard: the redaction
    // is server-flag-gated and has moved before (it un-redacted Sonnet 4.6 at
    // 2.1.159, re-redacted at Sonnet 5), so a future flip back to un-redacted
    // reasoning trips the `no Thinking text` assertion and tells us to re-enable
    // rendering. A genuinely multi-step prompt (with `--effort high`) is needed
    // to reliably *engage* thinking; the answer stays tiny per cost discipline.
    let adapter = ClaudeCodeAdapter::new();
    let mut agent = live_agent();
    agent.model = Some("sonnet".to_owned());
    agent.effort = Some("high".to_owned());
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "ultrathink. Reason step by step whether 1000003 is prime, then reply \
             with only yes or no.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let events: Vec<AdapterEvent> = stream.collect().await;

    // Thinking was engaged and streamed: a redacted block surfaces as `Liveness`
    // (the heartbeat that keeps a long thinking turn from falsely failing).
    let engaged_thinking = events
        .iter()
        .any(|e| matches!(e, AdapterEvent::Liveness { turn_id: t } if *t == turn_id));
    assert!(
        engaged_thinking,
        "expected the thinking block to stream as `Liveness` (redacted); got none. \
         If thinking stopped streaming entirely, re-probe (harness-behavior.md §3.2). \
         events: {events:?}"
    );

    // …but the prose is redacted: no un-redacted `Thinking` content chunk.
    let thinking_text: String = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk {
                kind: ContentKind::Thinking,
                text,
                ..
            } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        thinking_text.trim().is_empty(),
        "Sonnet now redacts thinking — expected no un-redacted `Thinking` prose, but \
         got some. The server redaction flag may have flipped back; re-probe per-model \
         (harness-behavior.md §3.2) and re-enable reasoning rendering. text: {thinking_text:?}"
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_multi_call_turn_context_occupancy_is_final_call() {
    // Context-occupancy drift guard for tool-use (multi-call) turns.
    //
    // A turn that calls a tool makes ≥2 model calls. Claude's terminal
    // `result.usage` reports usage SUMMED across those calls (verified on
    // 2.1.161: a 2-call turn's input / cache_read / cache_creation are the
    // per-call sums). Using that sum as window occupancy double-counts the
    // shared cached prefix and over-reports ~N× for an N-call turn. The adapter
    // therefore derives `context_input_tokens` from the FINAL assistant
    // message's own usage (the real current window contents), not from
    // `result.usage`.
    //
    // This is the exact assumption that can only be checked against the real
    // CLI: a fixture proves our parser maps the shapes, but only a live run
    // proves Claude still (a) emits per-message usage on each assistant message
    // and (b) sums it into `result.usage`. If a CLI bump changes either, the
    // occupancy bar silently regresses — this catches it.
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Use the Bash tool to run `echo hi`, then reply with only the word: done.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");

    let events: Vec<AdapterEvent> = stream.collect().await;

    // The test is only meaningful if a tool actually ran (forcing a 2nd model
    // call). If this fails, the prompt no longer triggers a tool call — fix the
    // prompt, don't weaken the assertion.
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AdapterEvent::ToolStarted { .. })),
        "prompt must trigger a tool call so the turn makes ≥2 model calls; events: {events:?}"
    );

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("should have a terminal TurnEnd");
    let AdapterEvent::TurnEnd {
        outcome: TurnOutcome::Completed,
        usage: Some(usage),
        context_window_source,
        model,
        ..
    } = terminal
    else {
        panic!("expected TurnEnd(Completed) with usage, got: {terminal:?}");
    };

    // The summed-across-calls total that `result.usage` reports (the trap).
    let summed_total = usage.input_tokens
        + usage.cached_input_tokens.unwrap_or(0)
        + usage.cache_creation_input_tokens.unwrap_or(0);
    let occupancy = usage
        .context_input_tokens
        .expect("context_input_tokens must be populated for a Claude turn");
    let occupancy_after_turn = usage
        .context_tokens_after_turn
        .expect("context_tokens_after_turn must be populated for a Claude turn");

    assert!(occupancy > 0, "occupancy must be non-zero, got 0");
    assert!(
        occupancy_after_turn >= occupancy,
        "post-turn occupancy must include the final parent call's output"
    );
    assert!(
        occupancy < summed_total,
        "occupancy ({occupancy}) must be the FINAL call's prompt size — strictly less than the \
         across-call sum `result.usage` reports ({summed_total}). Equal/greater means the adapter \
         regressed to using the summed total, which over-reports the context bar on tool-use turns."
    );
    let window = usage
        .context_window
        .expect("a normal Claude multi-call turn must report a context window");
    let ContextWindowSource::StreamOnly {
        model: selected_model,
    } = context_window_source
        .as_ref()
        .expect("a Claude context window must carry stream-only provenance")
    else {
        panic!("Claude context window must be stream-only");
    };
    assert_eq!(
        Some(selected_model),
        model.as_ref(),
        "context-window provenance must retain the resolved final assistant model"
    );
    assert!(
        occupancy_after_turn <= u64::from(window),
        "post-turn occupancy ({occupancy_after_turn}) must not exceed the context window ({window})"
    );
}

/// The `(cost, output tokens)` a successful turn reported on its `TurnEnd`.
///
/// Refuses anything that could make a usage comparison pass vacuously: the
/// turn must complete, produce a reply, and report non-zero cost and output — a
/// failed dispatch (logged out, over quota) can carry zero telemetry that adds
/// up to a zero saved total just as well as real numbers do.
fn turn_end_cost_and_output(events: &[AdapterEvent]) -> (f64, u64) {
    let replied = events.iter().any(|e| {
        matches!(
            e,
            AdapterEvent::ContentChunk { text, kind: ContentKind::Text, .. } if !text.trim().is_empty()
        )
    });
    assert!(replied, "the turn must produce a reply; events: {events:?}");
    let usage = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                usage,
                ..
            } => usage.clone(),
            _ => None,
        })
        .unwrap_or_else(|| panic!("a completed TurnEnd carrying usage; events: {events:?}"));
    let cost = usage.total_cost_usd.expect("Claude reports a cost");
    assert!(cost > 0.0, "a real turn costs something; got {cost}");
    assert!(
        usage.output_tokens > 0,
        "a real turn produces output tokens"
    );
    (cost, usage.output_tokens)
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_resumed_turn_reports_its_own_usage_not_the_sessions() {
    // Drift guard for the session-seeded totals (2.1.277+): every `-p` process
    // saves a `cost-state` on exit and the next `--resume` starts its
    // `total_cost_usd` / `modelUsage` from it, so an unadjusted second turn
    // reports turn 1 + turn 2. The session's own saved total is the ground
    // truth: per-turn values are right exactly when they add up to it. Under
    // the regression turn 1 is counted twice and the sum overshoots.
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let cwd = tmp.path().canonicalize().expect("canonical cwd");
    let adapter = ClaudeCodeAdapter::new();
    let mut agent = live_agent();
    agent.model = Some("haiku".to_owned());
    let Some(SessionLocator::Uuid(session_id)) = agent.session_locator else {
        panic!("live_agent pre-mints a uuid locator");
    };

    let mut reported = Vec::new();
    for _ in 0..2 {
        let events: Vec<AdapterEvent> = adapter
            .dispatch(
                &agent,
                &cwd,
                "Reply with the single word 'ack'.",
                Uuid::now_v7(),
                DispatchOptions::default(),
            )
            .await
            .expect("dispatch should succeed with real claude")
            .collect()
            .await;
        reported.push(turn_end_cost_and_output(&events));
    }

    let path = claude_session_file_path(&home_dir(), &cwd, &session_id);
    let saved = std::fs::read_to_string(&path)
        .expect("session file")
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|record| record["type"] == "cost-state")
        .expect("claude saves a cost-state on exit (2.1.277+)");
    let saved_cost = saved["totalCostUSD"].as_f64().expect("totalCostUSD");
    let saved_output: u64 = saved["modelUsage"]
        .as_object()
        .expect("modelUsage")
        .values()
        .map(|entry| entry["outputTokens"].as_u64().expect("outputTokens"))
        .sum();

    let (cost_sum, output_sum) = reported
        .iter()
        .fold((0.0, 0), |(cost, output), (c, o)| (cost + c, output + o));
    assert!(
        (cost_sum - saved_cost).abs() < 1e-6,
        "per-turn costs {reported:?} must add up to the session's saved \
         ${saved_cost}, not overshoot it"
    );
    assert_eq!(
        output_sum, saved_output,
        "per-turn output tokens {reported:?} must add up to the session's saved total"
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_resume_reuses_session() {
    // Verifies that session state persists across turns: the first turn uses
    // --session-id to create the session; the second reuses the same session_id
    // and the adapter automatically switches to --resume.
    let adapter = ClaudeCodeAdapter::new();
    let session_id = Uuid::now_v7();

    let agent1 = AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "session-test-1".to_owned(),
        harness: HarnessKind::ClaudeCode,
        session_locator: Some(SessionLocator::Uuid(session_id)),
        created_at: chrono::Utc::now(),
    };

    let turn1 = Uuid::now_v7();
    let stream1 = adapter
        .dispatch(
            &agent1,
            Path::new("/tmp"),
            "Say ACK",
            turn1,
            DispatchOptions::default(),
        )
        .await
        .expect("first dispatch with fresh session_id should succeed");
    let events1: Vec<AdapterEvent> = stream1.collect().await;
    let completed1 = events1.iter().any(|e| {
        matches!(
            e,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )
    });
    assert!(completed1, "first turn should complete");

    // Second turn reuses the same session_id — adapter detects the session file
    // and switches to --resume automatically.
    let agent2 = AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "session-test-2".to_owned(),
        harness: HarnessKind::ClaudeCode,
        session_locator: Some(SessionLocator::Uuid(session_id)),
        created_at: chrono::Utc::now(),
    };

    let turn2 = Uuid::now_v7();
    let stream2 = adapter
        .dispatch(
            &agent2,
            Path::new("/tmp"),
            "Say ACK again",
            turn2,
            DispatchOptions::default(),
        )
        .await
        .expect("second dispatch reusing session_id should succeed");
    let events2: Vec<AdapterEvent> = stream2.collect().await;
    let completed2 = events2.iter().any(|e| {
        matches!(
            e,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )
    });
    assert!(
        completed2,
        "second turn with same session_id should complete"
    );
}

/// The same two-turn resume, but from a cwd whose name contains `_`.
///
/// `live_claude_resume_reuses_session` runs in `/tmp`, so it only exercises
/// paths made of `/` and alphanumerics — it passed for months while any agent
/// in a directory like `switchboard-mcp_oauth` was permanently stranded.
/// Claude Code collapses every non-alphanumeric character in the cwd (`_` and
/// spaces included) when naming its session-storage directory; if
/// Switchboard's `encode_cwd` disagrees, the adapter looks in a directory that
/// does not exist, concludes "first turn," and passes `--session-id` for a
/// session that already exists — which claude rejects with "Session ID … is
/// already in use" on every subsequent turn.
///
/// Pins the encoding against the real CLI, where a unit test can only pin it
/// against our own belief about the CLI.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_resume_reuses_session_in_underscored_cwd() {
    let adapter = ClaudeCodeAdapter::new();
    let session_id = Uuid::now_v7();

    // A *stable* path, not a fresh TempDir: claude creates a session directory
    // under the developer's real `~/.claude/projects/`, which this test cannot
    // clean up. A random cwd per run would leave a new directory behind every
    // time and clutter their own `claude --resume` picker. The `/tmp`-based
    // sibling test reuses one directory for the same reason.
    let cwd = std::env::temp_dir().join("sw_live_probe_underscored");
    std::fs::create_dir_all(&cwd).expect("create underscored cwd");
    let cwd = cwd.canonicalize().expect("canonicalize cwd");
    assert!(
        cwd.to_string_lossy().contains('_'),
        "the cwd must contain an underscore for this test to mean anything"
    );

    let agent = |name: &str| AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: name.to_owned(),
        harness: HarnessKind::ClaudeCode,
        session_locator: Some(SessionLocator::Uuid(session_id)),
        created_at: chrono::Utc::now(),
    };

    let completed = async |a: AgentRecord, prompt: &str| -> bool {
        let stream = adapter
            .dispatch(&a, &cwd, prompt, Uuid::now_v7(), DispatchOptions::default())
            .await
            .expect("dispatch should succeed");
        let events: Vec<AdapterEvent> = stream.collect().await;
        events.iter().any(|e| {
            matches!(
                e,
                AdapterEvent::TurnEnd {
                    outcome: TurnOutcome::Completed,
                    ..
                }
            )
        })
    };

    assert!(
        completed(agent("underscore-1"), "Say ACK").await,
        "first turn should create the session"
    );

    // Assert the encoding *directly*, not just via the second turn succeeding.
    // Without this the test infers correctness from claude currently rejecting
    // a reused `--session-id`; a future CLI that tolerated that would let this
    // go green with a wrong encoder — restoring the exact false confidence the
    // test exists to remove. This also fails with a diagnosable message.
    let expected = claude_session_file_path(&home_dir(), &cwd, &session_id);
    assert!(
        expected.exists(),
        "claude wrote its session somewhere other than {}; `encode_cwd` and the \
         CLI disagree about how to encode {}",
        expected.display(),
        cwd.display()
    );

    assert!(
        completed(agent("underscore-2"), "Say ACK again").await,
        "second turn must resume, not re-create: a `--session-id` here fails \
         with \"Session ID … is already in use\""
    );
}

/// Every keyed agent turn of `parent` must appear in `child` with identical
/// `hydration_key`, `started_at`, **and rendered content**. This is what the
/// imported-history rendering and the keyed merge stand on — a CLI bump that
/// dropped inherited replies, restamped copied records at fork time, or
/// regenerated per-turn ids would keep prompt-level assertions green while
/// breaking hydration. Content is compared too, because identity alone would
/// pass a fork that preserved record ids while emptying the replies.
/// (Raw-record lineage — `parentUuid` chains, `promptSource` — is asserted by
/// M3's raw fixture; the loader normalizes those away.)
fn assert_agent_identities_inherited(parent: &[Turn], child: &[Turn]) {
    /// (`key`, `started_at`) → the turn's concatenated text items, so a match
    /// asserts the reply survived rather than just its envelope.
    fn keyed_content(turns: &[Turn]) -> Vec<((String, chrono::DateTime<chrono::Utc>), String)> {
        turns
            .iter()
            .filter_map(|t| match t {
                Turn::Agent {
                    hydration_key: Some(key),
                    started_at,
                    items,
                    ..
                } => {
                    let text: String = items
                        .iter()
                        .filter_map(|i| match i {
                            TurnItem::Text { text, .. } => Some(text.clone()),
                            _ => None,
                        })
                        .collect();
                    Some(((key.clone(), *started_at), text))
                }
                _ => None,
            })
            .collect()
    }
    let parent_turns = keyed_content(parent);
    let child_turns = keyed_content(child);
    assert!(
        !parent_turns.is_empty(),
        "the seeded parent must have at least one keyed agent turn"
    );
    for (identity, text) in &parent_turns {
        let matched = child_turns
            .iter()
            .find(|(child_identity, _)| child_identity == identity);
        let (_, child_text) = matched.unwrap_or_else(|| {
            panic!(
                "the parent's agent turn {identity:?} must appear in the child with identical \
                 identity; child has: {:?}",
                child_turns.iter().map(|(i, _)| i).collect::<Vec<_>>()
            )
        });
        assert_eq!(
            child_text, text,
            "inherited agent turn {identity:?} must keep its content"
        );
    }
}

/// Assert a parent-seeding turn completed. Both fork tests seed a parent
/// session before exercising the fork; without this, an auth/quota failure on
/// the seed surfaces much later as `got: ""` at the BANANA assertion — the
/// worst place to start debugging a live test months from now.
fn assert_seed_completed(events: &[AdapterEvent]) {
    assert!(
        events.iter().any(|e| matches!(
            e,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )),
        "seeding the parent session did not complete (auth/quota?): {events:?}"
    );
}

/// The text of a Claude session-file record's message: the string itself, or
/// the joined `text` blocks of a content array.
fn session_record_text(record: &serde_json::Value) -> String {
    match record.pointer("/message/content") {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(serde_json::Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
            .collect(),
        _ => String::new(),
    }
}

/// Asserts the fork's session file shows a first dispatch cancelled mid-turn:
/// the file exists, holds the inherited prompt and then the interrupted one, and
/// has no saved model reply that ended the interrupted turn. A reply ended the
/// turn when its assistant record carries a final `stop_reason`, the signal the
/// session reader uses to call a turn complete.
fn assert_fork_cancelled_mid_turn(child: &Path, inherited: &str, interrupted: &str) {
    let child_text = std::fs::read_to_string(child).unwrap_or_else(|error| {
        panic!(
            "the cancel at first content must leave the fork's session file in \
             place (harness-behavior.md §3.5), but {} could not be read: {error}",
            child.display()
        )
    });
    let records: Vec<serde_json::Value> = child_text
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("torn line in the fork's session file: {error}"))
        })
        .collect();
    let user_prompt_at = |needle: &str| -> Option<usize> {
        records.iter().position(|record| {
            record.get("type").and_then(serde_json::Value::as_str) == Some("user")
                && session_record_text(record).contains(needle)
        })
    };
    let inherited_at = user_prompt_at(inherited).unwrap_or_else(|| {
        panic!("the fork's session file must hold the inherited parent prompt ({inherited:?})")
    });
    let interrupted_at = user_prompt_at(interrupted).unwrap_or_else(|| {
        panic!("the fork's session file must hold the interrupted prompt ({interrupted:?})")
    });
    assert!(
        inherited_at < interrupted_at,
        "the inherited prompt must come before the interrupted one in the fork's session file"
    );
    // Records on model `<synthetic>` are Claude's own placeholders, such as the "No
    // response requested." it saves when it resumes an interrupted turn, not model
    // replies. A reply saved mid-message has a missing or null `stop_reason`, and
    // `tool_use` and `pause_turn` continue a turn. Any other value, a non-string or
    // one added later included, counts as finished, so the test fails on it.
    let finished: Vec<&serde_json::Value> = records[interrupted_at + 1..]
        .iter()
        .filter(|record| {
            record.get("type").and_then(serde_json::Value::as_str) == Some("assistant")
                && record
                    .pointer("/message/model")
                    .and_then(serde_json::Value::as_str)
                    != Some("<synthetic>")
        })
        .filter_map(|record| record.pointer("/message/stop_reason"))
        .filter(|reason| {
            !reason.is_null() && !matches!(reason.as_str(), Some("tool_use" | "pause_turn"))
        })
        .collect();
    assert!(
        finished.is_empty(),
        "Claude saved a reply that ended the interrupted turn (stop_reason {finished:?}), \
         so the cancel landed after the turn finished and the retry would resume a \
         completed fork"
    );
}

/// Dispatch one live turn and cancel it at its first content event, returning
/// the events the stream carried. Fails if the stream has not ended within 2
/// minutes of the spawn, after up to 10 more seconds of cleanup: the dispatch
/// stalled before any content, or the cancel did not end it.
async fn dispatch_and_cancel_at_first_content(
    adapter: &ClaudeCodeAdapter,
    agent: &AgentRecord,
    cwd: &Path,
    prompt: &str,
) -> Vec<AdapterEvent> {
    let token = tokio_util::sync::CancellationToken::new();
    let mut stream = adapter
        .dispatch(
            agent,
            cwd,
            prompt,
            Uuid::now_v7(),
            DispatchOptions {
                cancel_token: token.clone(),
                ..DispatchOptions::default()
            },
        )
        .await
        .expect("the dispatch to cancel should spawn");
    let deadline = std::time::Duration::from_mins(2);
    let mut events: Vec<AdapterEvent> = Vec::new();
    let drained = tokio::time::timeout(deadline, async {
        while let Some(event) = stream.next().await {
            if matches!(event, AdapterEvent::ContentChunk { .. }) {
                token.cancel();
            }
            events.push(event);
        }
    })
    .await;
    if drained.is_err() {
        // The test runtime is single-threaded: the adapter kills Claude's process
        // group only while the test keeps polling the stream after the cancel, so
        // panicking at once would leave Claude's children running.
        token.cancel();
        let cleanup = std::time::Duration::from_secs(10);
        let closed =
            tokio::time::timeout(cleanup, async { while stream.next().await.is_some() {} })
                .await
                .is_ok();
        let cleanup_outcome = if closed {
            "the stream then closed after a cancel".to_string()
        } else {
            format!(
                "the stream was still open {cleanup:?} after a cancel, so Claude's processes may still be running"
            )
        };
        panic!(
            "the dispatch did not end within {deadline:?}: it produced no content to \
             cancel at, or the cancel did not end the stream. {cleanup_outcome}. \
             Events: {events:?}"
        );
    }
    events
}

/// Dispatch one live turn and return its events plus the concatenated streamed
/// text. The fork tests each run several turns; inlining the collect-and-filter
/// at every one of them is what pushed them past the line limit.
async fn fork_turn(
    adapter: &ClaudeCodeAdapter,
    agent: &AgentRecord,
    cwd: &Path,
    prompt: &str,
) -> (Vec<AdapterEvent>, String) {
    let stream = adapter
        .dispatch(
            agent,
            cwd,
            prompt,
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("live dispatch should succeed");
    let events: Vec<AdapterEvent> = stream.collect().await;
    let text = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    (events, text)
}

/// The whole fork contract against the real CLI: a forked agent's first
/// dispatch inherits the parent's context, lands on the session id **we**
/// pre-generated (not one Claude chose), leaves the parent's file untouched,
/// and writes a child file the transcript parser reads back as full inherited
/// history. A CLI bump that changed `--fork-session`'s interaction with
/// `--session-id`, or stopped copying prior turns into the child, would break
/// forking in ways no fixture test can see.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_fork_inherits_context_on_the_caller_assigned_session() {
    let adapter = ClaudeCodeAdapter::new();
    // Stable cwd, canonicalized — same reasoning as the sibling resume tests: a
    // fresh random directory per run would leave a new project dir behind in the
    // developer's real `~/.claude/projects/` every time. Canonicalizing is
    // load-bearing (macOS `temp_dir()` is a symlink): the path used for the
    // session-file lookup must be the one claude itself resolves.
    let cwd = std::env::temp_dir().join("sw_live_probe_fork");
    std::fs::create_dir_all(&cwd).expect("create fork probe cwd");
    let cwd = cwd.canonicalize().expect("canonicalize cwd");

    let parent_session = Uuid::now_v7();
    let parent = AgentRecord {
        session_locator: Some(SessionLocator::Uuid(parent_session)),
        ..live_agent()
    };
    let (seed_events, _) = fork_turn(
        &adapter,
        &parent,
        &cwd,
        "Remember: the secret word is BANANA. Reply with only the word ack.",
    )
    .await;
    assert_seed_completed(&seed_events);

    let parent_path = claude_session_file_path(&home_dir(), &cwd, &parent_session);
    let parent_before = std::fs::read(&parent_path).expect("parent session file");

    // The fork: its own pre-generated locator plus provenance pointing at the
    // parent's session. `build_args` turns that into
    // `--resume <parent> --session-id <own> --fork-session`.
    let fork_session = Uuid::now_v7();
    let fork = AgentRecord {
        session_locator: Some(SessionLocator::Uuid(fork_session)),
        forked_from_session: Some(parent_session),
        ..live_agent()
    };
    let (events, text) = fork_turn(
        &adapter,
        &fork,
        &cwd,
        "What is the secret word? Reply with only that word.",
    )
    .await;
    assert!(
        text.contains("BANANA"),
        "the fork must inherit the parent's context, got: {text:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )),
        "the fork's first turn must complete"
    );

    // The branch landed on OUR id — this is what lets a fork pre-generate its
    // locator at registration instead of capturing one from the stream.
    assert!(
        claude_session_file_path(&home_dir(), &cwd, &fork_session).exists(),
        "the fork must write the session file we named, not one claude chose"
    );
    assert_eq!(
        std::fs::read(&parent_path).expect("parent session file"),
        parent_before,
        "forking must not modify the parent's session file"
    );

    // The parser reads the child back as inherited history, not just the new
    // turn — this is what makes the forked agent's transcript render.
    let loaded = load_claude_transcript(&home_dir(), &cwd, fork_session, fork.id)
        .expect("the forked session file must load");
    let prompts: Vec<String> = loaded
        .turns
        .iter()
        .filter_map(|t| match t {
            Turn::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        prompts.iter().any(|p| p.contains("secret word is BANANA")),
        "the parent's prompt must be present in the fork's transcript, got: {prompts:?}"
    );
    assert!(
        prompts
            .iter()
            .any(|p| p.contains("What is the secret word")),
        "the fork's own prompt must be present too, got: {prompts:?}"
    );

    // Inherited AGENT turns must survive with identity intact — see
    // `assert_agent_identities_inherited`.
    let parent_loaded = load_claude_transcript(&home_dir(), &cwd, parent_session, parent.id)
        .expect("the parent session file must load");
    assert_agent_identities_inherited(&parent_loaded.turns, &loaded.turns);

    // Second turn: provenance is still set, but the fork's own file now exists,
    // so this must be a plain resume — re-forking here would discard the fork's
    // own history on every send.
    fork_turn(&adapter, &fork, &cwd, "Reply with only the word ack2.").await;
    let after = load_claude_transcript(&home_dir(), &cwd, fork_session, fork.id)
        .expect("the forked session file must still load");
    let after_prompts = after
        .turns
        .iter()
        .filter(|t| matches!(t, Turn::User { .. }))
        .count();
    assert!(
        after_prompts > prompts.len(),
        "the second turn must append to the fork's own session, not re-fork it \
         (prompts before: {}, after: {after_prompts})",
        prompts.len()
    );
}

/// Cancelling a fork's **first** dispatch must never strand the agent. Because
/// fork-vs-resume is derived from whether the fork's own session file exists,
/// recovery must hold for whichever state the cancel leaves behind: file
/// absent → the next send re-forks; file present → it resumes the copy.
/// (Probing found only those two states — never a partial file — but that is a
/// bounded observation at one CLI version, not a guarantee; see
/// harness-behavior.md §3.5. The recovery invariant asserted here is
/// state-independent, and the deterministic per-state arg coverage lives in
/// the `build_args` unit tests.)
///
/// The cancel lands at the turn's first content, so this test exercises the
/// *present* state, and checks it on disk before the retry: Claude writes the
/// child file, holding the parent's copy and the fork's own prompt, before the
/// model's first output (harness-behavior.md §3.5). The *absent* state needs a
/// cancel before the copy, and only the unit tests cover it. Cancelling on an
/// event rather than after a fixed delay keeps a fast model from finishing the
/// turn before the cancel lands.
///
/// The cancelled turn's prompt is deliberately long-running — an exception to
/// AGENTS.md's tiny-response cost discipline, because the test needs a window
/// in which the cancel can actually land.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_fork_recovers_from_a_cancelled_first_dispatch() {
    let adapter = ClaudeCodeAdapter::new();
    // Stable, canonicalized cwd — see the sibling fork test.
    let cwd = std::env::temp_dir().join("sw_live_probe_fork_cancel");
    std::fs::create_dir_all(&cwd).expect("create fork-cancel probe cwd");
    let cwd = cwd.canonicalize().expect("canonicalize cwd");

    let parent_session = Uuid::now_v7();
    let parent = AgentRecord {
        session_locator: Some(SessionLocator::Uuid(parent_session)),
        ..live_agent()
    };
    let (seed_events, _) = fork_turn(
        &adapter,
        &parent,
        &cwd,
        "Remember: the secret word is BANANA. Reply with only the word ack.",
    )
    .await;
    assert_seed_completed(&seed_events);

    let fork_session = Uuid::now_v7();
    let fork = AgentRecord {
        session_locator: Some(SessionLocator::Uuid(fork_session)),
        forked_from_session: Some(parent_session),
        ..live_agent()
    };

    // Cancel the fork's first dispatch mid-flight, exactly as the dispatcher's
    // cancel path does (the token kills the subprocess group).
    // Long enough that the model cannot finish between its first content and the
    // kill: Fable 5.2 once saved a whole 50-number answer first (harness-behavior.md
    // §3.5). A shortened answer would end the turn and fail the disk check for the
    // wrong reason.
    let interrupted_prompt = "Write every whole number from 1 to 1000 in order, one per line. \
         Write all 1000 numbers, with no other text, and do not skip or abbreviate any.";
    let cancelled_events =
        dispatch_and_cancel_at_first_content(&adapter, &fork, &cwd, interrupted_prompt).await;

    // The cancel must have genuinely interrupted the turn. The adapter's
    // cancel contract is to end the stream WITHOUT a terminal event (the
    // dispatcher synthesizes the Cancelled terminal) — so any `TurnEnd` here
    // means the turn ended before the cancel landed and this run proved
    // nothing the happy-path test doesn't. Fail loudly rather than pass
    // vacuously.
    assert!(
        cancelled_events
            .iter()
            .any(|e| matches!(e, AdapterEvent::ContentChunk { .. })),
        "the first dispatch produced no content, so the cancel never fired. \
         Events: {cancelled_events:?}"
    );
    assert!(
        !cancelled_events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnEnd { .. })),
        "the first dispatch completed before the cancel landed — the test \
         exercised nothing; widen the prompt. Events: {cancelled_events:?}"
    );

    // The stream alone cannot prove the cancel interrupted the turn: the adapter
    // sends a completed `TurnEnd` only after Claude's process exits, so a cancel
    // that lands after Claude saved its whole answer still ends the stream
    // without one.
    assert_fork_cancelled_mid_turn(
        &claude_session_file_path(&home_dir(), &cwd, &fork_session),
        "BANANA",
        interrupted_prompt,
    );

    // The child file exists, so the next send resumes it rather than forking
    // again, and the resumed fork must still know the parent's context.
    let (recovery_events, text) = fork_turn(
        &adapter,
        &fork,
        &cwd,
        "What is the secret word? Reply with only that word.",
    )
    .await;
    assert!(
        text.contains("BANANA"),
        "a cancelled first dispatch must not cost the fork its inherited context, got: {text:?}"
    );
    // Streaming the right text isn't recovery on its own — the turn must also
    // reach a Completed terminal, or the fork is still broken in a way the
    // content assertion alone would miss.
    assert!(
        recovery_events.iter().any(|e| matches!(
            e,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )),
        "the recovery turn must complete: {recovery_events:?}"
    );
    assert!(
        claude_session_file_path(&home_dir(), &cwd, &fork_session).exists(),
        "the fork must end up on its own pre-generated session id"
    );
}

/// The backend contract the staleness refresh stands on: continuing a session
/// (a second turn appended to the file, exactly as a TUI continuation does)
/// makes a re-read return the new turn with a **new, distinct** `hydration_key`
/// while the first turn's key stays **identical** — so the frontend keyed merge
/// adds the new turn exactly once and never re-duplicates the existing one. A
/// CLI bump that reused an id across turns, or changed an existing turn's id on
/// resume, would silently break refresh (drop or duplicate turns); this catches
/// it live.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_refresh_picks_up_appended_turn() {
    let adapter = ClaudeCodeAdapter::new();
    let session_id = Uuid::now_v7();
    let agent_id = Uuid::now_v7();
    let agent = AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: agent_id,
        project_id: Uuid::now_v7(),
        name: "refresh-test".to_owned(),
        harness: HarnessKind::ClaudeCode,
        session_locator: Some(SessionLocator::Uuid(session_id)),
        created_at: chrono::Utc::now(),
    };

    let _: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Say ACK",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("first dispatch should succeed")
        .collect()
        .await;
    let after_one = load_claude_transcript(&home_dir(), Path::new("/tmp"), session_id, agent_id)
        .expect("hydrate after the first turn");
    let keys_one = agent_hydration_keys(&after_one);
    assert_eq!(keys_one.len(), 1, "one agent turn after the first dispatch");

    // Second turn resumes the same session → appends to the same file, like a TUI
    // continuation the refresh exists to pick up.
    let _: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Say ACK again",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("second dispatch should succeed")
        .collect()
        .await;
    let after_two = load_claude_transcript(&home_dir(), Path::new("/tmp"), session_id, agent_id)
        .expect("hydrate after the second turn");
    let keys_two = agent_hydration_keys(&after_two);

    assert_eq!(
        keys_two.len(),
        2,
        "two agent turns after the second dispatch"
    );
    assert_eq!(
        keys_two[0], keys_one[0],
        "the first turn's key is unchanged across the re-read (no spurious dup on refresh)"
    );
    assert_ne!(
        keys_two[0], keys_two[1],
        "the appended turn carries a new, distinct key (merge adds it exactly once)"
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_dash_leading_prompt_completes() {
    // Canary: a prompt beginning with `-` must dispatch and complete. `claude`'s
    // parser (commander) takes the prompt as a positional, so without the `--`
    // separator a leading-dash prompt aborts with `unknown option '- …'`. Doubles
    // as a drift tripwire if a CLI bump changes prompt parsing.
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "- Reply with the single word 'ack' and nothing else.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with a dash-leading prompt");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        text.to_lowercase().contains("ack"),
        "expected 'ack' in response text, got: {text:?}"
    );

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("should have a terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "dash-leading prompt must complete, got: {terminal:?}"
    );
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live-claude"]
async fn live_claude_unescaped_plugin_is_still_a_zero_turn_synthetic_command() {
    // Negative control for the adapter workaround below. If Claude stops
    // intercepting a bare slash-leading positional, this test fails and tells us
    // the transport-only space may no longer be necessary.
    let mut command = tokio::process::Command::new("claude");
    command
        .args([
            "-p",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--verbose",
            "--dangerously-skip-permissions",
            "--session-id",
            &Uuid::now_v7().to_string(),
            "--",
            "/plugin",
        ])
        .current_dir("/tmp")
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), command.output())
        .await
        .expect("bare /plugin probe timed out")
        .expect("claude should run");
    assert!(
        output.status.success(),
        "bare /plugin probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let records: Vec<serde_json::Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert!(records.iter().any(|record| {
        record.get("type").and_then(serde_json::Value::as_str) == Some("assistant")
            && record
                .pointer("/message/model")
                .and_then(serde_json::Value::as_str)
                == Some("<synthetic>")
            && record
                .pointer("/message/content")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block.get("type").and_then(serde_json::Value::as_str) == Some("text")
                            && block
                                .get("text")
                                .and_then(serde_json::Value::as_str)
                                .is_some_and(|text| !text.is_empty())
                    })
                })
    }));
    assert!(records.iter().any(|record| {
        record.get("type").and_then(serde_json::Value::as_str) == Some("result")
            && record.get("num_turns").and_then(serde_json::Value::as_u64) == Some(0)
            && record.get("is_error").and_then(serde_json::Value::as_bool) == Some(false)
            && record
                .get("modelUsage")
                .and_then(serde_json::Value::as_object)
                .is_some_and(serde_json::Map::is_empty)
    }));
    assert!(!records.iter().any(|record| {
        record.get("type").and_then(serde_json::Value::as_str) == Some("assistant")
            && record
                .pointer("/message/model")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|model| model != "<synthetic>")
    }));
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live-claude"]
async fn live_claude_slash_leading_prompt_reaches_model() {
    // Claude 2.1.223 routes a bare `/plugin` positional through its local command
    // parser and emits a zero-token `<synthetic>` response. The adapter's single
    // transport-only leading space must keep an ordinary Switchboard message on
    // the model path. This is a real-CLI drift guard because fixture tests can
    // prove our argv shape but not Anthropic's parsing behavior.
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let events: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "/plugin",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with a slash-leading prompt")
        .collect()
        .await;

    let text: String = events
        .iter()
        .filter_map(|event| match event {
            AdapterEvent::ContentChunk { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !text.trim().is_empty(),
        "bare slash-leading prompt must produce a model response"
    );
    assert!(matches!(
        events
            .iter()
            .find(|event| matches!(event, AdapterEvent::TurnEnd { .. })),
        Some(AdapterEvent::TurnEnd {
            outcome: TurnOutcome::Completed,
            model: Some(_),
            ..
        })
    ));
}

// --- Codex live tests ---
//
// The adapter passes `--trust`, so a Codex live test that runs in a git repo or
// a folder with `.codex/`, using the developer's real `CODEX_HOME`, writes a
// permanent trust entry into their `config.toml`. Use an isolated `CODEX_HOME`
// where the test allows. A plain temporary folder gets no entry.

fn live_codex_agent() -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "live-codex-agent".to_owned(),
        harness: HarnessKind::Codex,
        // A fresh Codex agent has no locator until its first dispatch captures
        // one (emitted as a `SessionLocatorCaptured` event, persisted by the
        // dispatcher onto the record).
        session_locator: None,
        created_at: chrono::Utc::now(),
    }
}

/// The Codex locator carried by a dispatch's capture event, or `None` on resume.
fn codex_capture(events: &[AdapterEvent]) -> Option<(String, chrono::NaiveDate)> {
    events.iter().find_map(|e| match e {
        AdapterEvent::SessionLocatorCaptured {
            locator:
                SessionLocator::Codex {
                    thread_id,
                    partition_date,
                },
        } => Some((thread_id.clone(), *partition_date)),
        _ => None,
    })
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
#[allow(clippy::too_many_lines)]
async fn live_codex_world_state_yields_inventory() {
    // **The most fragile read in the whole card.** Codex writes its loaded
    // skills as a *markdown block* meant for the model to read
    // (`world_state.state.host_skills.body`) — name, description and a
    // root-relative path per line, with the roots in a table above. There is
    // no structured alternative: neither Codex's `--json` stream nor its
    // config files name the skills it actually loaded. A fixture proves our
    // parser handles the shape we recorded; only this notices when OpenAI
    // rewords the block.
    //
    // **Two turns on one session**, because the second is what a fixture
    // physically cannot test: `SessionMeta` used to be emitted on the first
    // turn only, and the inventory changes between turns (a skill installed,
    // a command approved). The gate is gone, and only a real resume proves it.
    //
    // **Personality is requested explicitly**, through a wrapper that adds
    // `-c personality=…`, because Codex has no default for it: on a machine
    // whose config leaves it unset the row is legitimately absent. A value
    // other than the common `pragmatic` proves the row shows what this test
    // asked for rather than whatever the developer configured. The wrapper
    // runs the real `codex` with the developer's own login; nothing is copied.
    let tmp = tempfile::TempDir::new().unwrap();
    let wrapper = codex_wrapper_requesting_personality(tmp.path(), LIVE_CODEX_PERSONALITY);
    let adapter = CodexAdapter::with_binary_path(&wrapper);
    let agent = live_codex_agent();

    let turn1 = Uuid::now_v7();
    let stream1 = adapter
        .dispatch(
            &agent,
            tmp.path(),
            "Reply with the single word 'ack' and nothing else.",
            turn1,
            DispatchOptions::default(),
        )
        .await
        .expect("first dispatch should succeed");
    let events1: Vec<AdapterEvent> = stream1.collect().await;

    let inventory = events1
        .iter()
        .find_map(|e| match e {
            AdapterEvent::SessionMeta { inventory, .. } => Some(inventory),
            _ => None,
        })
        .expect("Codex must emit SessionMeta after its enrichment read");

    // Shape, never names or counts: which skills a developer has installed is
    // account state, not a contract.
    let skills = inventory
        .skills
        .as_deref()
        .expect("the rollout's `host_skills` block must still yield skills");
    assert!(
        !skills.is_empty(),
        "`host_skills` parsed to zero skills — the markdown format has almost certainly moved; \
         the card's Skills section is now empty and nothing offline would notice"
    );
    // Codex leaves descriptions out by default since 0.176.0
    // (`omit_skill_descriptions`), so a skill may have none, but none may be
    // the path marker the reader failed to split off.
    assert!(
        skills.iter().all(|s| s
            .description
            .as_deref()
            .is_none_or(|d| !d.starts_with("(file: "))),
        "a `host_skills` path was read as a description — the entry shape moved: {skills:?}"
    );
    assert!(
        skills
            .iter()
            .any(|s| s.path.as_deref().is_some_and(|p| p.starts_with('/'))),
        "at least one skill path must expand to an absolute path via the roots table — a short \
         path everywhere means the `### Skill roots` heading moved: {skills:?}"
    );

    // The settings line and the approved-command allowlist come out of
    // `turn_context` and `world_state.permissions`, both undocumented.
    let settings = inventory
        .settings
        .as_deref()
        .expect("`turn_context` + `world_state.environments` must still yield settings pairs");
    let labels: Vec<&str> = settings.iter().map(|p| p.label.as_str()).collect();
    for expected in [
        "Sandbox",
        "Approval policy",
        "Personality",
        "Shell",
        "Timezone",
    ] {
        assert!(
            labels.contains(&expected),
            "the settings line must still carry `{expected}`; got {labels:?}"
        );
    }
    // Since Codex 0.163 the first turn writes its own `thread_settings_applied`,
    // the only record that carries the personality, so the row shows the
    // requested value from turn one.
    assert!(
        settings
            .iter()
            .any(|p| p.label == "Personality" && p.value == LIVE_CODEX_PERSONALITY),
        "the first turn's settings must show the requested personality; got {settings:?}"
    );
    assert!(
        inventory.approved_commands.is_some(),
        "`world_state.permissions.approved_command_prefixes` must still be reported — absent \
         hides the allowlist section entirely"
    );

    // Turn 2 (resume): the gate removal. A once-per-session emission would
    // leave this turn with no `SessionMeta` at all, and the card frozen on
    // the agent's first-turn environment.
    let (thread_id, partition_date) =
        codex_capture(&events1).expect("first dispatch emits a captured Codex locator");
    let resumed_agent = AgentRecord {
        session_locator: Some(SessionLocator::Codex {
            thread_id: thread_id.clone(),
            partition_date,
        }),
        ..agent.clone()
    };
    let turn2 = Uuid::now_v7();
    let stream2 = adapter
        .dispatch(
            &resumed_agent,
            tmp.path(),
            "Reply with the single word 'ack' and nothing else.",
            turn2,
            DispatchOptions::default(),
        )
        .await
        .expect("resume dispatch should succeed");
    let events2: Vec<AdapterEvent> = stream2.collect().await;

    let resumed_inventory = events2
        .iter()
        .find_map(|e| match e {
            AdapterEvent::SessionMeta { inventory, .. } => Some(inventory),
            _ => None,
        })
        .expect(
            "Codex must emit SessionMeta on a RESUME turn too — the inventory changes between \
             turns, and a first-turn-only emission freezes the card on turn one's environment",
        );
    assert!(
        resumed_inventory
            .skills
            .as_deref()
            .is_some_and(|s| !s.is_empty()),
        "the resume turn's inventory must be read fresh from the rollout, not left empty"
    );
    // Since Codex 0.162 the personality reaches the rollout only through a
    // `thread_settings_applied` record, which a resumed turn writes (and,
    // since 0.163, the first turn too). Both turns request the same
    // personality, so only a record written after the first turn's
    // `task_complete` proves the resume wrote its own. It is read straight
    // from the file rather than through our parser, so a parser bug cannot
    // agree with itself: its absence means Codex stopped writing one on
    // resume, and a different value means the requested personality no
    // longer reaches it. The row check after it proves the card still shows
    // the personality on a resumed turn; it cannot tell which turn's record
    // supplied it.
    let rollout = switchboard_harness::codex::session_file::locate_session_file(
        &home_dir(),
        partition_date,
        &thread_id,
    )
    .expect("the resumed session's rollout must be on disk");
    let recorded = resumed_thread_settings(&rollout).expect(
        "the resumed turn must write a `thread_settings_applied` record after the first turn's \
         `task_complete`",
    );
    assert_eq!(
        recorded["personality"], LIVE_CODEX_PERSONALITY,
        "the resumed turn's `thread_settings_applied` must carry the requested personality; \
         got {recorded}"
    );
    let shown: Vec<(&str, &str)> = resumed_inventory
        .settings
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|p| (p.label.as_str(), p.value.as_str()))
        .collect();
    assert!(
        shown.contains(&("Personality", LIVE_CODEX_PERSONALITY)),
        "a resumed turn's settings must show the personality its `thread_settings_applied` \
         recorded; got {shown:?}"
    );
}

/// The personality `live_codex_world_state_yields_inventory` requests. Not
/// `pragmatic`, the value a developer is most likely to have configured, so a
/// pass proves the requested value arrived.
const LIVE_CODEX_PERSONALITY: &str = "friendly";

/// Write an executable wrapper that runs the real `codex` from `PATH` with
/// `-c personality="<personality>"` ahead of the adapter's own arguments.
fn codex_wrapper_requesting_personality(dir: &Path, personality: &str) -> std::path::PathBuf {
    let path = dir.join("codex-with-personality");
    std::fs::write(
        &path,
        format!("#!/bin/sh\nexec codex -c 'personality=\"{personality}\"' \"$@\"\n"),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// The `thread_settings` object of the last `thread_settings_applied` record
/// written after the rollout's first `task_complete`, that is by a later turn,
/// read as raw JSON. `None` when no later turn wrote one.
fn resumed_thread_settings(rollout: &Path) -> Option<serde_json::Value> {
    let is_event = |record: &serde_json::Value, kind: &str| {
        record["type"] == "event_msg" && record["payload"]["type"] == kind
    };
    let content = std::fs::read_to_string(rollout).unwrap();
    content
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .skip_while(|record| !is_event(record, "task_complete"))
        .skip(1)
        .filter(|record| is_event(record, "thread_settings_applied"))
        .last()
        .map(|record| record["payload"]["thread_settings"].clone())
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
// One cohesive end-to-end assertion sequence (completion + enrichment ordering
// + rate-limit/SessionMeta shape + sidecar); splitting it across helpers would
// scatter a single turn's drift-detection checks for no real gain.
#[allow(clippy::too_many_lines)]
async fn live_codex_basic_turn_completes() {
    // Use a tempdir as cwd so the sidecar is written to a clean location
    // (avoids leaving state under the repo).
    let tmp = tempfile::TempDir::new().unwrap();
    let adapter = CodexAdapter::new();
    let agent = live_codex_agent();
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            tmp.path(),
            "Reply with the single word 'ack' and nothing else.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real codex");

    let events: Vec<AdapterEvent> = stream.collect().await;

    let text: String = events
        .iter()
        .filter_map(|e| {
            if let AdapterEvent::ContentChunk { text, .. } = e {
                Some(text.clone())
            } else {
                None
            }
        })
        .collect();
    assert!(
        text.to_lowercase().contains("ack"),
        "expected 'ack' in response text, got: {text:?}"
    );

    let terminal_idx = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("should have a terminal TurnEnd");
    let terminal = &events[terminal_idx];
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed), got: {terminal:?}"
    );

    // Post-terminal enrichment must fire for Codex turns:
    // - TurnEnd.usage.context_window is enriched from the session file's
    //   task_started.model_context_window (Codex's stream doesn't carry it).
    // - TurnEnd.usage token fields are replaced by the session file's
    //   token_count.info.last_token_usage (the stream's turn.completed.usage
    //   is thread-cumulative). The live parser stamps context_input_tokens
    //   None, so a Some here proves the real CLI still writes the
    //   last_token_usage shape the overlay depends on — drift guard.
    // - SessionMeta fires on the first turn carrying model + cli_version +
    //   the merged MCP servers / skills registries.
    // - No RateLimitEvent: the rollout still writes token_count.rate_limits, but
    //   it reports one unnamed bucket whichever limit it describes, so quotas are
    //   asked for over the app-server protocol instead — see
    //   `live_codex_account_usage_read_returns_named_buckets`, which is where the
    //   payload-shape drift guard for Codex quotas now lives.
    match terminal {
        AdapterEvent::TurnEnd { usage: Some(u), .. } => {
            assert!(
                u.context_window.is_some(),
                "TurnEnd.usage.context_window must be enriched from session file (got None)"
            );
            let occupancy = u
                .context_input_tokens
                .expect("per-turn usage overlay must fill context_input_tokens from the session file's last_token_usage");
            assert!(
                occupancy > 0 && occupancy <= u64::from(u.context_window.unwrap()),
                "occupancy must be a sane fraction of the window, got {occupancy} of {:?}",
                u.context_window
            );
        }
        _ => panic!("expected TurnEnd with Some(usage), got: {terminal:?}"),
    }
    let session_meta_idx = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::SessionMeta { .. }))
        .expect("SessionMeta must fire on first turn for Codex");
    assert!(
        terminal_idx < session_meta_idx,
        "enrichment events must arrive after TurnEnd in order: TurnEnd → SessionMeta"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::RateLimitEvent { .. })),
        "Codex must emit no rate-limit event from its rollout — its quotas come from \
         the account read, which names every limit the account holds"
    );

    // SessionMeta shape: structural-only checks. mcp_servers / skills lists
    // are developer-environment-dependent (we don't pin a particular ~/.codex
    // setup), so just assert the model + harness_version are non-empty and
    // tools is the documented vec![].
    match &events[session_meta_idx] {
        AdapterEvent::SessionMeta {
            model,
            harness_version,
            inventory,
            ..
        } => {
            assert!(!model.is_empty(), "model must be set from turn_context");
            assert!(
                !harness_version.is_empty(),
                "harness_version must be set from session_meta.cli_version"
            );
            assert!(
                inventory.tools.is_none(),
                "the reader reports no tools for Codex; absent, not empty"
            );
        }
        _ => unreachable!(),
    }

    // The first turn emits a capture event with the thread_id + partition-date
    // (the dispatcher persists it to the registry; no sidecar is written).
    let (thread_id, _date) =
        codex_capture(&events).expect("first dispatch emits a captured Codex locator");
    assert!(
        !thread_id.is_empty(),
        "captured thread_id must be non-empty"
    );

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
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_model_and_effort_dispatch() {
    // `-m <model>` is plan-gated (only the account's entitled models are
    // accepted), so we pin `gpt-6-luna` — the cheapest current-generation
    // model — rather than switching models; the across-turns *effort*
    // assertion lives elsewhere. Here we prove the flags are accepted
    // end-to-end (dispatch completes, model surfaces in SessionMeta) — a
    // rejected `-m`/`-c` would 400 and fail the turn.
    let tmp = tempfile::TempDir::new().unwrap();
    let adapter = CodexAdapter::new();
    let mut agent = live_codex_agent();
    agent.model = Some("gpt-6-luna".to_owned());
    agent.effort = Some("high".to_owned());
    let turn_id = Uuid::now_v7();

    let stream = adapter
        .dispatch(
            &agent,
            tmp.path(),
            "Reply with the single word 'ack' and nothing else.",
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real codex");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "dispatch with model+effort must complete; got {terminal:?}"
    );
    let model = session_meta_model(&events).expect("Codex emits SessionMeta with model on turn 1");
    assert!(
        model.contains("gpt-6-luna"),
        "selected `-m gpt-6-luna` must surface in SessionMeta.model; got {model:?}"
    );
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_astra_dispatches_and_hydrates() {
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = CodexAdapter::new();
    let agent_id = Uuid::now_v7();
    let mut agent = live_codex_agent();
    agent.id = agent_id;
    agent.model = Some("gpt-6.3-astra".to_owned());
    agent.effort = Some("low".to_owned());

    let events: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Reply with the single word 'ack' and nothing else.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("Astra dispatch")
        .collect()
        .await;

    let (model, effort) = turn_end_model_effort(&events).expect("Astra TurnEnd");
    assert_eq!(model.as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(effort.as_deref(), Some("low"));
    assert!(
        events.iter().any(|event| matches!(
            event,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )),
        "Astra dispatch must complete; got {events:?}"
    );

    let (thread_id, date) = codex_capture(&events).expect("captured Astra locator");
    let hydrated = load_codex_transcript(&home_dir(), cwd.path(), &thread_id, Some(date), agent_id)
        .expect("hydrate Astra rollout");
    let hydrated_model_effort: Vec<_> = hydrated
        .turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::Agent { model, effort, .. } => Some((model.clone(), effort.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        hydrated_model_effort,
        vec![(Some("gpt-6.3-astra".to_owned()), Some("low".to_owned()))]
    );
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_resume_reuses_session() {
    // Memorize-then-recall: definitive proof that resume restores prior
    // turn's context. Token-count growth would also signal "system prompts
    // and tool registry are being resent" — a weaker test. The recall
    // pattern fails iff Codex genuinely loses the conversation state.
    let tmp = tempfile::TempDir::new().unwrap();
    let adapter = CodexAdapter::new();
    let agent = live_codex_agent();

    // Turn 1: ask Codex to remember a specific word (fresh agent → first
    // dispatch captures the locator).
    let turn1 = Uuid::now_v7();
    let stream1 = adapter
        .dispatch(
            &agent,
            tmp.path(),
            "Remember the word 'mango'. Reply with only 'ok'.",
            turn1,
            DispatchOptions::default(),
        )
        .await
        .expect("first dispatch should succeed");
    let events1: Vec<AdapterEvent> = stream1.collect().await;

    // Simulate the dispatcher: fold the captured locator onto the agent so the
    // next dispatch resumes via the registry-stored locator (the production
    // factory live-reads it from `agents_by_id`).
    let (thread_id, partition_date) =
        codex_capture(&events1).expect("first dispatch emits a captured Codex locator");
    let resumed_agent = AgentRecord {
        model: None,
        effort: None,
        session_locator: Some(SessionLocator::Codex {
            thread_id,
            partition_date,
        }),
        ..agent.clone()
    };

    // Turn 2 (resume): ask Codex to recall the word. The prompt deliberately
    // begins with `-` (a markdown bullet) — the exact shape that crashed the
    // resume path in production before the `--` end-of-options separator was
    // added to `build_args`. A leading-dash prompt would otherwise make clap
    // abort with `unexpected argument '- '` and fail the turn.
    let turn2 = Uuid::now_v7();
    let stream2 = adapter
        .dispatch(
            &resumed_agent,
            tmp.path(),
            "- What word did I ask you to remember? Reply with only that word.",
            turn2,
            DispatchOptions::default(),
        )
        .await
        .expect("resume dispatch should succeed");
    let events2: Vec<AdapterEvent> = stream2.collect().await;
    let recall_text: String = events2
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        recall_text.to_lowercase().contains("mango"),
        "resume must restore the prior turn's context: turn2 reply was {recall_text:?}"
    );

    // A resume reuses the record's locator and emits no further capture event.
    assert!(
        codex_capture(&events2).is_none(),
        "a resume must not re-capture the locator"
    );
}

/// A project pointed at its moved folder resumes its threads from the new path.
/// Since codex 0.172.0 a resume runs in the folder saved with the thread unless
/// the command passes `-C`, and here that folder no longer exists.
#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_resume_runs_in_the_project_folder_after_the_folder_moves() {
    let parent = tempfile::TempDir::new().unwrap();
    let before = parent.path().join("before");
    let after = parent.path().join("after");
    std::fs::create_dir(&before).unwrap();
    let adapter = CodexAdapter::new();
    let agent = live_codex_agent();
    let completed = |events: &[AdapterEvent]| {
        events.iter().any(|event| {
            matches!(
                event,
                AdapterEvent::TurnEnd {
                    outcome: TurnOutcome::Completed,
                    ..
                }
            )
        })
    };

    let first: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            &before,
            "Reply with the single word 'ack' and nothing else.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("first dispatch")
        .collect()
        .await;
    assert!(
        completed(&first),
        "the first turn must complete; events: {first:?}"
    );
    let (thread_id, partition_date) =
        codex_capture(&first).expect("first dispatch emits a captured Codex locator");
    std::fs::rename(&before, &after).unwrap();
    let resumed_agent = AgentRecord {
        session_locator: Some(SessionLocator::Codex {
            thread_id: thread_id.clone(),
            partition_date,
        }),
        ..agent
    };

    let events: Vec<AdapterEvent> = adapter
        .dispatch(
            &resumed_agent,
            &after,
            "Run the shell command `pwd` once, then reply with only its output.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("resume dispatch")
        .collect()
        .await;
    assert!(
        completed(&events),
        "the resumed turn must complete; events: {events:?}"
    );

    // `pwd` can print the folder through the `/var` to `/private/var` link.
    let canonical = std::fs::canonicalize(&after).unwrap();
    let paths = [after.to_str().unwrap(), canonical.to_str().unwrap()];
    let succeeded: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            AdapterEvent::ToolCompleted {
                output,
                is_error: false,
                ..
            } => Some(output.trim()),
            _ => None,
        })
        .collect();
    assert!(
        succeeded.iter().any(|output| paths.contains(output)),
        "no successful tool call printed {paths:?}; events: {events:?}"
    );
    // The model can pass `pwd` a working folder of its own, so the output alone
    // does not show where the turn ran; the folder Codex records for it does.
    let rollout = switchboard_harness::codex::session_file::locate_session_file(
        &home_dir(),
        partition_date,
        &thread_id,
    )
    .expect("the resumed thread's rollout must be on disk");
    let content = std::fs::read_to_string(&rollout).unwrap();
    let resumed_cwd = content
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|record| record["type"] == "turn_context")
        .and_then(|record| record["payload"]["cwd"].as_str().map(str::to_owned));
    assert!(
        resumed_cwd
            .as_deref()
            .is_some_and(|cwd| paths.contains(&cwd)),
        "the resumed turn's `turn_context.cwd` must be one of {paths:?}; got {resumed_cwd:?}"
    );
}

/// Compress a rollout as Codex does (zstd, same name plus `.zst`, plain file
/// deleted). Does nothing when there is no plain file to compress.
fn compress_rollout(plain: &Path, compressed: &Path) {
    if let Ok(content) = std::fs::read(plain) {
        std::fs::write(compressed, zstd::encode_all(content.as_slice(), 3).unwrap()).unwrap();
        std::fs::remove_file(plain).unwrap();
    }
}

/// The user prompts of a hydrated transcript, in order.
fn user_texts(transcript: &switchboard_harness::LoadedTranscript) -> Vec<&str> {
    transcript
        .turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_compressed_rollout_loads_forks_and_resumes() {
    // Codex compresses a rollout nobody has written to for a week and turns it
    // back into plain `.jsonl` before appending to it. This compresses a
    // throwaway session the same way, then checks: the loader reads the
    // compressed file; Codex can fork it; a fork whose parent has since been
    // compressed again (the parent going a week idle after the fork) shows the
    // conversation it inherits; Codex still resumes the conversation from it;
    // and after that turn the plain file is back and the compressed one gone,
    // so the loader sees both turns. The fork is promptless, so it costs no
    // model call.
    const FIRST: &str = "Remember the word 'otter'. Reply with only 'ok'.";
    const SECOND: &str = "What word did I ask you to remember? Reply with only that word.";
    let tmp = tempfile::TempDir::new().unwrap();
    let home = home_dir();
    let adapter = CodexAdapter::new();
    let mut agent = live_codex_agent();
    agent.model = Some("gpt-6-luna".to_owned());
    agent.effort = Some("low".to_owned());

    let first = live_codex_turn(&adapter, &agent, tmp.path(), FIRST).await;
    let (thread_id, partition_date) =
        codex_capture(&first).expect("the first dispatch captures a locator");
    agent.session_locator = Some(SessionLocator::Codex {
        thread_id: thread_id.clone(),
        partition_date,
    });
    let plain = switchboard_harness::codex::session_file::locate_session_file(
        &home,
        partition_date,
        &thread_id,
    )
    .expect("the first turn's rollout must be on disk");
    let mut compressed_name = plain.file_name().unwrap().to_os_string();
    compressed_name.push(".zst");
    let compressed = plain.with_file_name(compressed_name);
    compress_rollout(&plain, &compressed);

    let load = || {
        load_codex_transcript(
            &home,
            tmp.path(),
            &thread_id,
            Some(partition_date),
            agent.id,
        )
        .expect("the rollout must load")
    };
    assert_eq!(user_texts(&load()), [FIRST]);

    let fork = fork_codex_session(
        Path::new("codex"),
        &home,
        tmp.path(),
        &thread_id,
        &agent.selection(),
        &CodexRunFlags {
            own_server_overrides: Vec::new(),
            trust: true,
        },
        CODEX_FORK_TIMEOUT,
    )
    .await
    .expect("forking a compressed session should succeed");
    // Codex decompresses the parent to fork it (observed 2026-10-16 @ 0.162.1).
    compress_rollout(&plain, &compressed);
    assert!(compressed.exists() && !plain.exists());
    let forked = load_codex_transcript(
        &home,
        tmp.path(),
        &fork.thread_id,
        Some(fork.partition_date),
        Uuid::now_v7(),
    )
    .expect("the fork must load");
    assert_eq!(
        user_texts(&forked),
        [FIRST],
        "the fork must show the conversation it inherits from the compressed parent"
    );

    let second = live_codex_turn(&adapter, &agent, tmp.path(), SECOND).await;
    let reply: String = second
        .iter()
        .filter_map(|event| match event {
            AdapterEvent::ContentChunk { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        reply.to_lowercase().contains("otter"),
        "Codex must resume the conversation from the compressed rollout; reply was {reply:?}"
    );
    assert!(
        plain.is_file(),
        "Codex must write the plain rollout back before appending to it"
    );
    assert!(
        !compressed.exists(),
        "Codex must delete the compressed copy once the plain rollout is back"
    );
    assert_eq!(user_texts(&load()), [FIRST, SECOND]);
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_fork_without_a_prompt_creates_an_idle_session_that_inherits_context() {
    // The promptless fork Switchboard uses to fork a Codex agent without
    // locking its parent for a whole turn: create the fork with no turn, then
    // send it an ordinary resume. The recall proves the fork carries the
    // parent's conversation; the absence of `task_started` proves creation ran
    // no turn. Pinned to the cheapest model at low effort, which also lets the
    // test check that the selection reaches the fork.
    let tmp = tempfile::TempDir::new().unwrap();
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME is set"));
    let adapter = CodexAdapter::new();
    let mut agent = live_codex_agent();
    agent.model = Some("gpt-6-luna".to_owned());
    agent.effort = Some("low".to_owned());

    let parent_events: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            tmp.path(),
            "Remember the code word 'KESTREL-58'. Reply with only 'ok'.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("parent dispatch should succeed")
        .collect()
        .await;
    let (parent_thread_id, _) =
        codex_capture(&parent_events).expect("the parent's first dispatch captures a locator");

    let fork = fork_codex_session(
        Path::new("codex"),
        &home,
        tmp.path(),
        &parent_thread_id,
        &agent.selection(),
        &CodexRunFlags {
            own_server_overrides: Vec::new(),
            trust: true,
        },
        CODEX_FORK_TIMEOUT,
    )
    .await
    .expect("a promptless fork should succeed");
    assert_ne!(fork.thread_id, parent_thread_id);

    let rollout = find_codex_session_file_for_attach(&home, &fork.thread_id)
        .expect("the fork's rollout exists")
        .0;
    let records: Vec<serde_json::Value> = std::fs::read_to_string(&rollout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        !records
            .iter()
            .any(|r| r["payload"]["type"] == "task_started"),
        "creating a fork must run no turn; records: {records:?}"
    );
    let meta = &records[0]["payload"];
    assert_eq!(
        meta["history_base"]["thread_id"], parent_thread_id,
        "the fork must point into its parent's rollout"
    );
    let recorded_cwd = std::path::PathBuf::from(meta["cwd"].as_str().expect("session_meta.cwd"));
    assert_eq!(
        std::fs::canonicalize(recorded_cwd).unwrap(),
        std::fs::canonicalize(tmp.path()).unwrap(),
        "the fork must belong to the folder it was created in"
    );
    let settings = records
        .iter()
        .find(|r| r["payload"]["type"] == "thread_settings_applied")
        .map(|r| &r["payload"]["thread_settings"])
        .expect("the fork records its settings");
    assert_eq!(settings["model"], "gpt-6-luna");
    assert_eq!(settings["reasoning_effort"], "low");

    let fork_agent = AgentRecord {
        id: Uuid::now_v7(),
        session_locator: Some(fork.into()),
        ..agent.clone()
    };
    let fork_events: Vec<AdapterEvent> = adapter
        .dispatch(
            &fork_agent,
            tmp.path(),
            "What code word did I ask you to remember? Reply with only that word.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("the fork's first turn should dispatch")
        .collect()
        .await;
    let reply: String = fork_events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        reply.to_uppercase().contains("KESTREL-58"),
        "the fork's first turn must see the parent's conversation; reply was {reply:?}"
    );
}

/// Dispatch one turn to `agent` in `cwd` and return its events.
async fn live_codex_turn(
    adapter: &CodexAdapter,
    agent: &AgentRecord,
    cwd: &Path,
    prompt: &str,
) -> Vec<AdapterEvent> {
    adapter
        .dispatch(
            agent,
            cwd,
            prompt,
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed")
        .collect()
        .await
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_fork_loads_the_parents_history_up_to_the_fork_point() {
    // The parent's history reaches a Codex fork only through the pointer the
    // fork's rollout stores, so this is the end-to-end proof that the loader
    // follows it, stops at the recorded cut-off, and never shows the parent's
    // later turns. Pinned to the cheapest model at low effort.
    const FIRST: &str = "Remember the word 'heron'. Reply with only 'ok'.";
    const SECOND: &str = "Remember the word 'willow'. Reply with only 'ok'.";
    const FORK_OWN: &str = "Reply with only 'ok'.";
    const AFTER_FORK: &str = "Remember the word 'quartz'. Reply with only 'ok'.";
    let tmp = tempfile::TempDir::new().unwrap();
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME is set"));
    let adapter = CodexAdapter::new();
    let mut parent = live_codex_agent();
    parent.model = Some("gpt-6-luna".to_owned());
    parent.effort = Some("low".to_owned());

    let first = live_codex_turn(&adapter, &parent, tmp.path(), FIRST).await;
    let (parent_thread_id, partition_date) =
        codex_capture(&first).expect("the parent's first dispatch captures a locator");
    parent.session_locator = Some(SessionLocator::Codex {
        thread_id: parent_thread_id.clone(),
        partition_date,
    });
    live_codex_turn(&adapter, &parent, tmp.path(), SECOND).await;

    let fork_locator = fork_codex_session(
        Path::new("codex"),
        &home,
        tmp.path(),
        &parent_thread_id,
        &parent.selection(),
        &CodexRunFlags {
            own_server_overrides: Vec::new(),
            trust: true,
        },
        CODEX_FORK_TIMEOUT,
    )
    .await
    .expect("a promptless fork should succeed");
    let fork = AgentRecord {
        id: Uuid::now_v7(),
        session_locator: Some(fork_locator.clone().into()),
        ..parent.clone()
    };
    live_codex_turn(&adapter, &fork, tmp.path(), FORK_OWN).await;
    live_codex_turn(&adapter, &parent, tmp.path(), AFTER_FORK).await;

    let transcript = load_codex_transcript(
        &home,
        tmp.path(),
        &fork_locator.thread_id,
        Some(fork_locator.partition_date),
        fork.id,
    )
    .expect("the fork's transcript loads");
    let prompts: Vec<&str> = transcript
        .turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    // Printed so a person can compare the order with the rollouts by hand.
    println!(
        "fork {} prompts in order: {prompts:#?}",
        fork_locator.thread_id
    );
    assert_eq!(
        prompts,
        [FIRST, SECOND, FORK_OWN],
        "the parent's two turns before the fork, then the fork's own, and never the \
         parent's turn after the fork"
    );
    assert!(
        transcript
            .turns
            .iter()
            .all(|turn| !matches!(turn, Turn::System { .. })),
        "a fork whose parent is intact carries no unavailable-history marker"
    );
}

// --- Antigravity live tests ---

fn live_antigravity_agent() -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "live-antigravity-agent".to_owned(),
        harness: HarnessKind::Antigravity,
        // Antigravity assigns the conversation UUID server-side; the adapter
        // captures it post-spawn and emits it as a `SessionLocatorCaptured`
        // event (the dispatcher persists it onto the record). Always None.
        session_locator: None,
        created_at: chrono::Utc::now(),
    }
}

/// Antigravity's sporadic server-side turn failure, matched **exactly**.
///
/// Measured out-of-band @ agy 1.1.19 (2026-08-23) at roughly 3–5% of turns,
/// independent of concurrency: 12/12 sequential turns clean, 6/6 at two-way,
/// 8/8 at eight-way, and 2 failures across 36 turns at four-way. It is
/// upstream and not something the adapter can prevent — production correctly
/// surfaces it verbatim as a `HarnessError` and the user re-sends.
const ANTIGRAVITY_TRANSIENT_ERROR: &str = "Agent execution terminated due to error.";

/// The same failure, as `agy` formats it on **stderr** in text mode. Adopting
/// `--output-format stream-json` moved this error onto stdout inside the
/// `result` event, where it arrives *unprefixed* — so both spellings are live
/// depending on which channel reported it, and a predicate keyed to only one
/// silently stops retrying. (That is exactly what happened when the stream
/// landed: the retry went quiet until a live run surfaced it. The exact-match
/// discipline is what made that loud instead of invisible.)
fn is_antigravity_transient_message(message: &str) -> bool {
    let message = message.trim();
    message == ANTIGRAVITY_TRANSIENT_ERROR
        || message
            .strip_prefix("Error: ")
            .is_some_and(|rest| rest == ANTIGRAVITY_TRANSIENT_ERROR)
}

/// Whether a turn's events are **exactly** that transient failure and nothing
/// else.
///
/// Three conditions, each closing a way a real failure could be retried away:
/// the stream carries exactly one terminal event (a double-`TurnEnd` is itself
/// a defect and must not be retried past), that terminal is a `HarnessError`
/// (so an `AuthFailure` or `AdapterFailure` carrying similar text never
/// matches), and its message equals the known string outright — not a
/// substring, so a compound message or a future rewording fails the test
/// instead of being absorbed.
fn is_antigravity_transient(events: &[AdapterEvent]) -> bool {
    let mut terminals = events.iter().filter_map(|e| match e {
        AdapterEvent::TurnEnd { outcome, .. } => Some(outcome),
        _ => None,
    });
    let (Some(outcome), None) = (terminals.next(), terminals.next()) else {
        return false;
    };
    matches!(
        outcome,
        TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message,
        } if is_antigravity_transient_message(message)
    )
}

/// Whether a direct `agy` run's stderr is **solely** the known transient.
///
/// Fail-closed on purpose. An earlier draft accepted "the transient is present
/// and no other line starts with `Error:`", which had a real hole: `agy`'s
/// auth line (`Authentication required…`) is not `Error:`-prefixed, so a
/// transient-plus-auth run would have been retried — masking the one failure
/// we least want hidden. Requiring the transient to be the only non-empty line
/// closes that without enumerating which other diagnostics are dangerous.
///
/// The cost is that unrelated benign chatter would stop the retry firing. That
/// is the safe direction to fail: a spurious red run is visible and fixed by
/// re-running, whereas a masked failure is silent. Every transient observed
/// while characterizing this (agy 1.1.19) wrote exactly this one line. If a
/// harmless preamble is ever observed, model that shape explicitly rather than
/// widening this to accept arbitrary company.
fn stderr_is_solely_antigravity_transient(stderr: &str) -> bool {
    let mut lines = stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    let (Some(only), None) = (lines.next(), lines.next()) else {
        return false;
    };
    is_antigravity_transient_message(only)
}

/// Whether a direct `agy --output-format stream-json` run failed with **only**
/// the known transient.
///
/// Fail-closed for the same reason as its stderr sibling, and held to the same
/// standard: exactly one terminal `result`, its error exactly the transient,
/// and no unparseable stdout line alongside it. A compound stream — the
/// transient plus a second terminal, or plus a diagnostic we cannot read — is
/// precisely the shape a real wire-format regression would take, and this
/// guard protects a drift tripwire, so retrying past that would blind the one
/// test whose whole job is to notice.
fn stdout_is_solely_antigravity_transient(stdout: &str) -> bool {
    let mut results = Vec::new();
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            // Unreadable output next to the transient: refuse to retry.
            return false;
        };
        if event["event"] == "result" {
            results.push(event);
        }
    }
    let [result] = results.as_slice() else {
        return false;
    };
    result["result"]["error"]
        .as_str()
        .is_some_and(is_antigravity_transient_message)
}

/// Whether a live dispatch may be retried after the known transient.
///
/// Default is [`RetryPolicy::Never`]: a caller that does not think about it
/// gets no retry, so forgetting costs a visible red run rather than a silently
/// duplicated request. Opting in is an assertion by the test author that
/// re-running this exact prompt is harmless — no dependence on prior
/// conversation state, and no side effect outside a disposable workspace that
/// running twice would corrupt.
#[derive(Clone, Copy, PartialEq)]
enum RetryPolicy {
    /// The prompt is idempotent and its workspace disposable.
    RetryOnKnownTransient,
    Never,
}

/// Dispatch one live Antigravity turn, retrying **once** when the caller opted
/// in and the turn came back as exactly [`ANTIGRAVITY_TRANSIENT_ERROR`].
///
/// **Why a retry exists at all.** The measured ~4% per-turn transient rate left
/// a suite this size at roughly even odds of a red run, and at that frequency
/// "just re-run it" becomes the habit — which is how a real regression gets
/// waved through. (This session's first suite run had exactly one failure, and
/// it was the genuine 1.1.19 tool-record regression.)
///
/// **Why it is opt-in rather than automatic.** Retrying re-sends a prompt that
/// may already have taken effect. A resume appends the request to a
/// conversation that already received it; even a first turn can run tools
/// before failing. Neither is undone by the remote conversation being
/// abandoned. So safety is a property of the *prompt*, which only the test
/// author knows — hence an explicit argument, defaulting to no retry.
///
/// **A resume is never retried, whatever the caller passes.** An Antigravity
/// record carries a `session_locator` only once a real conversation UUID has
/// been captured, so its presence is exactly "this dispatch resumes". Blocking
/// it here rather than trusting call sites makes the unsafe case
/// unrepresentable instead of merely discouraged.
///
/// It is **test-only**: production keeps surfacing this verbatim, because
/// auto-retrying real turns is a product decision that also spends the user's
/// quota. It retries **once**, and prints whenever it fires — or declines to —
/// so a rising failure rate stays visible instead of being absorbed.
async fn antigravity_live_turn(
    adapter: &AntigravityAdapter,
    agent: &AgentRecord,
    cwd: &Path,
    prompt: &str,
    turn_id: Uuid,
    policy: RetryPolicy,
) -> Vec<AdapterEvent> {
    let retryable = policy == RetryPolicy::RetryOnKnownTransient && agent.session_locator.is_none();
    for attempt in 1..=2 {
        let stream = adapter
            .dispatch(agent, cwd, prompt, turn_id, DispatchOptions::default())
            .await
            .expect("dispatch should succeed with real agy");
        let events: Vec<AdapterEvent> = stream.collect().await;
        if !is_antigravity_transient(&events) || attempt == 2 {
            return events;
        }
        if !retryable {
            eprintln!(
                "live_antigravity: upstream transient ({ANTIGRAVITY_TRANSIENT_ERROR}) NOT retried                  — this dispatch is a resume or opted out; re-run the suite"
            );
            return events;
        }
        eprintln!(
            "live_antigravity: retrying once after upstream transient ({ANTIGRAVITY_TRANSIENT_ERROR})"
        );
    }
    unreachable!("loop returns on the final attempt")
}

/// Guards the retry's exact-match discipline. Not `#[ignore]`d: it is a pure
/// predicate test and should run in `make test`, because the live path that
/// would otherwise exercise it fires on only ~4% of turns — far too rare to
/// catch a regression here. The failure this prevents is someone loosening
/// `==` to `contains` (or dropping the kind check) and thereby retrying away
/// genuine failures.
#[test]
fn antigravity_transient_matcher_is_exact() {
    fn failed(kind: FailureKind, message: &str) -> Vec<AdapterEvent> {
        vec![AdapterEvent::TurnEnd {
            turn_id: Uuid::now_v7(),
            outcome: TurnOutcome::Failed {
                kind,
                message: message.to_owned(),
            },
            ended_at: chrono::Utc::now(),
            usage: None,
            context_window_source: None,
            spend: None,
            model: None,
            effort: None,
            stable_message_id: None,
            first_message_id: None,
        }]
    }

    // Both spellings are live: unprefixed from the stream's `result.error`,
    // prefixed from agy's text-mode stderr formatting.
    assert!(is_antigravity_transient(&failed(
        FailureKind::HarnessError,
        ANTIGRAVITY_TRANSIENT_ERROR
    )));
    assert!(is_antigravity_transient(&failed(
        FailureKind::HarnessError,
        &format!("Error: {ANTIGRAVITY_TRANSIENT_ERROR}")
    )));

    // Near-misses that must NOT be retried away.
    for (kind, message) in [
        // A superstring — the substring temptation.
        (
            FailureKind::HarnessError,
            "Error: Agent execution terminated due to error. Details: quota",
        ),
        // Right text, wrong classification.
        (FailureKind::AdapterFailure, ANTIGRAVITY_TRANSIENT_ERROR),
        (FailureKind::AuthFailure, ANTIGRAVITY_TRANSIENT_ERROR),
        // Any other harness error, including a reworded future variant.
        (
            FailureKind::HarnessError,
            "Error: agent execution terminated due to an error",
        ),
        (
            FailureKind::HarnessError,
            "Error: timeout waiting for response",
        ),
    ] {
        let label = format!("{kind:?}");
        assert!(
            !is_antigravity_transient(&failed(kind, message)),
            "must not treat {message:?} ({label}) as the known transient"
        );
    }

    // A second terminal event makes the stream malformed; that is a defect in
    // its own right and must not be retried past, even though one of the two
    // terminals matches.
    let mut double = failed(FailureKind::HarnessError, ANTIGRAVITY_TRANSIENT_ERROR);
    double.extend(failed(FailureKind::HarnessError, "Error: something else"));
    assert!(!is_antigravity_transient(&double));

    // A non-terminal event alongside the transient is irrelevant — only the
    // terminal count is load-bearing.
    let mut with_chunk = vec![AdapterEvent::ContentChunk {
        turn_id: Uuid::now_v7(),
        kind: ContentKind::Text,
        text: "partial".to_owned(),
    }];
    with_chunk.extend(failed(
        FailureKind::HarnessError,
        ANTIGRAVITY_TRANSIENT_ERROR,
    ));
    assert!(is_antigravity_transient(&with_chunk));

    // A completed turn is never a retry candidate.
    assert!(!is_antigravity_transient(&[AdapterEvent::TurnEnd {
        turn_id: Uuid::now_v7(),
        outcome: TurnOutcome::Completed,
        ended_at: chrono::Utc::now(),
        usage: None,
        context_window_source: None,
        spend: None,
        model: None,
        effort: None,
        stable_message_id: None,
        first_message_id: None,
    }]));
    assert!(!is_antigravity_transient(&[]));
}

/// The direct-CLI retry criterion, held to the same exactness as the
/// event-side one. Also not `#[ignore]`d — same reasoning.
#[test]
fn stderr_transient_matcher_requires_the_transient_alone() {
    assert!(stderr_is_solely_antigravity_transient(
        ANTIGRAVITY_TRANSIENT_ERROR
    ));
    // Surrounding blank lines are not diagnostics.
    assert!(stderr_is_solely_antigravity_transient(&format!(
        "\n{ANTIGRAVITY_TRANSIENT_ERROR}\n\n"
    )));

    for stderr in [
        // A doubled prefix is not one of the two accepted spellings.
        &format!("Error: Error: {ANTIGRAVITY_TRANSIENT_ERROR}") as &str,
        // The hole this predicate exists to close: agy's auth line is not
        // `Error:`-prefixed, so an "any other Error: line" rule would have
        // retried this and hidden a login failure.
        &format!(
            "Authentication required. Please visit the URL to log in:\n{ANTIGRAVITY_TRANSIENT_ERROR}"
        ) as &str,
        // A compound failure whose second cause would be masked.
        &format!("{ANTIGRAVITY_TRANSIENT_ERROR}\nError: timeout waiting for response"),
        // Fails closed on unrecognized company rather than guessing it benign.
        &format!("some unrelated notice\n{ANTIGRAVITY_TRANSIENT_ERROR}"),
        // Near-miss text.
        "Error: agent execution terminated due to an error",
        "",
    ] {
        assert!(
            !stderr_is_solely_antigravity_transient(stderr),
            "must not retry on stderr: {stderr:?}"
        );
    }
}

/// The stream-side retry criterion, held to the same exactness as the stderr
/// one. Not `#[ignore]`d — the live path exercises it on only a few percent of
/// turns, far too rare to catch a regression here.
#[test]
fn stdout_transient_matcher_requires_a_single_clean_result() {
    let transient =
        |e: &str| format!(r#"{{"event":"result","result":{{"status":"ERROR","error":"{e}"}}}}"#);
    let init = r#"{"event":"init","conversation_id":"5a8dd0c7-3450-4048-a5fb-27ae8f663dee"}"#;

    // Ordinary shape: init, steps, one terminal carrying only the transient.
    assert!(stdout_is_solely_antigravity_transient(&format!(
        "{init}
{}
",
        transient(ANTIGRAVITY_TRANSIENT_ERROR)
    )));

    for stdout in [
        // Two terminals — malformed, and one of them would be masked.
        format!(
            "{}
{}",
            transient(ANTIGRAVITY_TRANSIENT_ERROR),
            transient("something else entirely")
        ),
        // Unreadable output beside the transient: refuse rather than guess.
        format!(
            "{}
not json at all",
            transient(ANTIGRAVITY_TRANSIENT_ERROR)
        ),
        // A different error.
        transient("timeout waiting for response"),
        // No terminal at all.
        init.to_owned(),
        String::new(),
    ] {
        assert!(
            !stdout_is_solely_antigravity_transient(&stdout),
            "must not retry on stdout: {stdout:?}"
        );
    }
}

/// The Antigravity conversation UUID carried by a dispatch's capture event, or
/// `None` on a resume (which reuses the record's locator and emits nothing).
fn antigravity_capture(events: &[AdapterEvent]) -> Option<Uuid> {
    events.iter().find_map(|e| match e {
        AdapterEvent::SessionLocatorCaptured {
            locator: SessionLocator::Uuid(uuid),
        } => Some(*uuid),
        _ => None,
    })
}

#[tokio::test]
#[ignore = "requires agy 1.5.22+ authenticated with a subscription — run with: make test-live-antigravity"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_reads_account_usage() {
    let response = switchboard_harness::antigravity::account_usage::read_usage_response(
        Path::new("agy"),
        switchboard_harness::antigravity::account_usage::ACCOUNT_USAGE_TIMEOUT,
    )
    .await
    .expect("the authenticated CLI must answer agy usage --json");
    assert!(
        response.raw()["num_turns"].as_u64() == Some(0),
        "usage must start no turn"
    );
    assert!(
        response.raw()["conversation_id"].as_str() == Some(""),
        "usage must create no conversation"
    );
    let usage = response
        .into_usage()
        .expect("command.data.groups must be an array");
    assert!(
        !usage.groups.is_empty(),
        "the subscription must report a pool"
    );
    let catalog = model_catalog::catalog().expect("antigravityModels.json parses");
    for group in &usage.groups {
        assert!(
            group["name"]
                .as_str()
                .is_some_and(|name| !name.trim().is_empty())
        );
        let membership = group["description"]
            .as_str()
            .and_then(|description| description.strip_prefix("Models within this group: "));
        assert!(membership.is_some_and(|models| !models.trim().is_empty()));
        for name in membership.unwrap_or_default().split(", ") {
            let name = name.trim();
            assert!(
                catalog.id_for_label(name).is_some(),
                "agy usage names the model {name:?}, which matches no label in \
                 desktop/src/lib/antigravityModels.json, so get_usage reports it by that name \
                 instead of an id. If `agy models` lists a model by this name, add it to the \
                 table's `models` or `left_out`. Otherwise the table cannot hold the name: record \
                 the finding in docs/harness-behavior.md and narrow this check."
            );
        }
        let buckets = group["buckets"]
            .as_array()
            .expect("a pool must carry buckets");
        assert!(!buckets.is_empty(), "a pool must carry at least one window");
        for bucket in buckets {
            assert!(
                bucket["id"]
                    .as_str()
                    .is_some_and(|id| !id.trim().is_empty())
            );
            assert!(
                bucket["name"]
                    .as_str()
                    .is_some_and(|name| !name.trim().is_empty())
            );
            assert!(matches!(bucket["window"].as_str(), Some("5h" | "weekly")));
            assert!(
                bucket["remaining_fraction"]
                    .as_f64()
                    .is_some_and(|fraction| (0.0..=1.0).contains(&fraction))
            );
            // agy omits reset_time from a pool's 5-hour window, which it marks
            // `disabled: true`, while the pool's weekly limit is used up.
            match bucket.get("reset_time") {
                Some(reset) => {
                    let reset = reset.as_str().expect("reset_time must be a string");
                    assert!(
                        matches!(reset.as_bytes().get(10), Some(b'T' | b't'))
                            && chrono::DateTime::parse_from_rfc3339(reset).is_ok(),
                        "reset_time must be RFC 3339 with a T separator"
                    );
                }
                None => assert!(
                    bucket["disabled"].as_bool() == Some(true),
                    "reset_time may be missing only from a window agy marks disabled"
                ),
            }
        }
    }
    let stored = serde_json::to_value(usage).unwrap();
    assert!(
        stored
            .as_object()
            .is_some_and(|object| object.len() == 1 && object.contains_key("groups"))
    );
}

async fn assert_antigravity_cli_lists_workspace_skill(cwd: &Path, skill: &str) {
    let mut command = tokio::process::Command::new("agy");
    command
        .args(["-p", "/skills", "--output-format", "json"])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), command.output())
        .await
        .expect("agy /skills must finish within 30 seconds")
        .expect("agy /skills should launch");
    let status = output.status;
    let stdout_empty = output.stdout.is_empty();
    let stderr_empty = output.stderr.is_empty();
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "agy /skills: {status}, stdout empty: {stdout_empty}, stderr empty: {stderr_empty}, \
             JSON error: {:?} at line {}, column {}",
            error.classify(),
            error.line(),
            error.column(),
        );
    });
    assert!(
        status.success(),
        "agy /skills: {status}, stdout empty: {stdout_empty}, stderr empty: {stderr_empty}, stdout is valid JSON"
    );
    assert_eq!(response["num_turns"].as_u64(), Some(0));
    let skills = response["command"]["data"]["skills"]
        .as_array()
        .expect("/skills must return command.data.skills");
    assert!(
        skills
            .iter()
            .any(|entry| entry["name"].as_str() == Some(skill)),
        "agy /skills must list the staged workspace skill {skill}"
    );
}

async fn assert_saved_antigravity_reply_model(home: &Path, conversation_id: Uuid) {
    let assert_model = |path: &Path| {
        let name = path
            .file_name()
            .expect("transcript file name")
            .to_string_lossy();
        let saved = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("{name}: cannot read saved transcript: {error}"));
        let answer = transcript_records(&saved)
            .filter(|record| {
                record["source"] == "MODEL"
                    && record["type"] == "PLANNER_RESPONSE"
                    && record["content"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty())
            })
            .last()
            .unwrap_or_else(|| panic!("{name}: no saved planner reply with answer text"));
        assert_eq!(
            answer["model"].as_str(),
            Some("gemini-4-neon-low"),
            "{name}: saved planner reply model"
        );
    };

    let compact = agy_paths::transcript_path(home, conversation_id);
    assert_model(&compact);
    let full = compact.with_file_name("transcript_full.jsonl");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if agy_paths::preferred_transcript_path(home, conversation_id) == full {
            assert_model(&full);
            eprintln!("transcript_full.jsonl checked: the saved planner model matched");
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            eprintln!("transcript_full.jsonl not checked: did not catch up within three seconds");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[tokio::test]
#[should_panic(expected = "transcript_full.jsonl: saved planner reply model")]
async fn antigravity_saved_reply_model_guard_rejects_missing_full_metadata() {
    let home = tempfile::TempDir::new().unwrap();
    let conversation_id = Uuid::now_v7();
    let compact = agy_paths::transcript_path(home.path(), conversation_id);
    std::fs::create_dir_all(compact.parent().unwrap()).unwrap();
    std::fs::write(
        &compact,
        "{\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"ack\",\"model\":\"gemini-4-neon-low\"}\n",
    )
    .unwrap();
    std::fs::write(
        compact.with_file_name("transcript_full.jsonl"),
        "{\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"ack\"}\n",
    )
    .unwrap();

    assert_saved_antigravity_reply_model(home.path(), conversation_id).await;
}

#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_basic_turn_completes() {
    const SKILL: &str = "switchboard-live-workspace-skill";
    let tmp = tempfile::TempDir::new().unwrap();
    let skill_dir = tmp.path().join(".agents/skills").join(SKILL);
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        format!("---\nname: {SKILL}\ndescription: An inert inventory test fixture.\n---\n\nNo actions.\n"),
    )
    .unwrap();
    assert_antigravity_cli_lists_workspace_skill(tmp.path(), SKILL).await;

    let adapter = AntigravityAdapter::new();
    let agent = AgentRecord {
        model: Some("gemini-4-neon".to_owned()),
        effort: Some("low".to_owned()),
        ..live_antigravity_agent()
    };
    let turn_id = Uuid::now_v7();

    let events = antigravity_live_turn(
        &adapter,
        &agent,
        tmp.path(),
        "Reply with the single word 'ack' and nothing else.",
        turn_id,
        // Fresh conversation, no tools, disposable tempdir.
        RetryPolicy::RetryOnKnownTransient,
    )
    .await;

    // Assistant text comes from the transcript's per-turn `PLANNER_RESPONSE`
    // record, not stdout: `agy`'s stdout replays the whole conversation on
    // resume, so the transcript is the clean per-turn source (tool lifecycle
    // and thinking are tailed from the same file).
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        text.to_lowercase().contains("ack"),
        "expected 'ack' in transcript-derived response text, got: {text:?}"
    );

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("should have a terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "expected TurnEnd(Completed), got: {terminal:?}"
    );

    let inventory = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::SessionMeta { inventory, .. } => Some(inventory),
            _ => None,
        })
        .expect("Antigravity must emit SessionMeta post-terminal");
    assert!(
        inventory.tools.is_none(),
        "Antigravity announces no tool inventory — absent, not empty"
    );
    let _: &Option<Vec<_>> = &inventory.mcp_servers;
    let assert_workspace_skill = |inventory: &switchboard_harness::SessionInventory,
                                  source: &str| {
        let skills = inventory.skills.as_ref().expect("skills inventory present");
        assert_eq!(
            skills.iter().filter(|s| s.name == SKILL).count(),
            1,
            "{source} must list the staged workspace skill once"
        );
    };
    assert_workspace_skill(inventory, "SessionMeta");

    // The first turn emits a capture event carrying the conversation UUID (the
    // dispatcher persists it to the registry; no sidecar is written).
    let conversation_id =
        antigravity_capture(&events).expect("first dispatch emits a captured Antigravity locator");
    assert!(
        !conversation_id.is_nil(),
        "captured conversation UUID must be non-nil"
    );
    assert_saved_antigravity_reply_model(&home_dir(), conversation_id).await;
    let loaded =
        load_antigravity_transcript(&home_dir(), tmp.path(), Some(conversation_id), agent.id)
            .expect("load the saved Antigravity conversation");
    assert!(!loaded.turns.is_empty(), "the saved transcript must load");
    assert_workspace_skill(&loaded.meta.expect("reopened meta").inventory, "reopen");

    let sidecar = tmp
        .path()
        .join(".switchboard")
        .join("projects")
        .join(agent.project_id.to_string())
        .join("sessions")
        .join(format!("{}.antigravity.jsonl", agent.id));
    assert!(
        !sidecar.exists(),
        "the adapter no longer writes a session-link sidecar"
    );
}

#[tokio::test]
#[ignore = "requires agy installed — run with: make test-live-antigravity"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_logged_out_fast_fails() {
    let tmp = tempfile::TempDir::new().unwrap();
    // This test relies on agy looking under HOME for its sign-in.
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let agy = switchboard_harness::subprocess::resolve_binary(Path::new("agy")).unwrap();
    std::os::unix::fs::symlink(agy, tmp.path().join("real-agy")).unwrap();
    let wrapper = tmp.path().join("agy-wrapper");
    for (path, script) in [
        (tmp.path().join("open"), "#!/bin/sh\nexit 0\n"),
        (
            wrapper.clone(),
            r#"#!/bin/sh
scratch=${0%/*}
agy=$(/usr/bin/readlink "$scratch/real-agy") || exit 1
exec /usr/bin/env -i HOME="$scratch/home" PATH="$scratch:$PATH" "$agy" "$@" </dev/null
"#,
        ),
    ] {
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let adapter = AntigravityAdapter::with_binary_and_home(wrapper, &home);
    let cancel = tokio_util::sync::CancellationToken::new();
    let started = std::time::Instant::now();
    let mut stream = adapter
        .dispatch(
            &live_antigravity_agent(),
            tmp.path(),
            "Reply with only ack.",
            Uuid::now_v7(),
            DispatchOptions {
                cancel_token: cancel.clone(),
                ..DispatchOptions::default()
            },
        )
        .await
        .expect("dispatch should launch with an empty HOME");
    let fast_fail_limit = std::time::Duration::from_secs(30);
    let Ok(events) = tokio::time::timeout(fast_fail_limit, (&mut stream).collect::<Vec<_>>()).await
    else {
        cancel.cancel();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.collect::<Vec<_>>(),
        )
        .await;
        panic!(
            "the adapter did not stop the sign-in wait within {} seconds",
            fast_fail_limit.as_secs()
        );
    };
    match events.iter().find_map(|event| match event {
        AdapterEvent::TurnEnd { outcome, .. } => Some(outcome),
        _ => None,
    }) {
        Some(TurnOutcome::Completed) => panic!("an empty HOME no longer hides agy's sign-in"),
        Some(TurnOutcome::Failed {
            kind: FailureKind::AuthFailure,
            ..
        }) => {}
        _ => panic!("expected AuthFailure from the isolated sign-in test"),
    }
    assert!(antigravity_capture(&events).is_none());
    eprintln!(
        "logged-out Antigravity fast-fail: {:.3}s",
        started.elapsed().as_secs_f64()
    );
}

#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live-antigravity"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_finishes_after_reading_auth_diagnostic_text() {
    let tmp = tempfile::TempDir::new().unwrap();
    let diagnostic = "Error: authentication timed out.";
    std::fs::write(tmp.path().join("note.txt"), diagnostic).unwrap();
    let events = antigravity_live_turn(
        &AntigravityAdapter::new(),
        &live_antigravity_agent(),
        tmp.path(),
        "Run `cat note.txt >&2`, then reply with only ack.",
        Uuid::now_v7(),
        RetryPolicy::RetryOnKnownTransient,
    )
    .await;
    assert!(events.iter().any(|event| matches!(
        event,
        AdapterEvent::TurnEnd {
            outcome: TurnOutcome::Completed,
            ..
        }
    )));
    assert!(
        events.iter().any(|event| {
            let AdapterEvent::ToolCompleted {
                tool_use_id,
                output,
                is_error: false,
                ..
            } = event
            else {
                return false;
            };
            output.contains(diagnostic)
                && events.iter().any(|start| {
                    matches!(
                        start,
                        AdapterEvent::ToolStarted { tool_use_id: started_id, name, .. }
                            if started_id == tool_use_id && name == "run_command"
                    )
                })
        }),
        "expected a successful run_command result containing the diagnostic"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AdapterEvent::ContentChunk { kind: ContentKind::Text, text, .. } if text.trim() == "ack"
    )));
}

#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_cli_log_names_the_conversation() {
    // The adapter's PRIMARY conversation-id capture reads `agy`'s own
    // `--log-file` (a `Created conversation <uuid>` line) — deterministic and
    // concurrency-safe, unlike the prompt-correlation fallback. That log line is
    // a Google-internal debug string, so a CLI bump could move it; if it did,
    // the adapter would silently fall back and the other live tests would still
    // pass, masking the drift. This test guards the log contract directly: run
    // real `agy` exactly as the adapter does and assert its `--log-file` still
    // names the conversation in the form `conversation_id_from_log` parses.
    let tmp = tempfile::TempDir::new().unwrap();
    let log = tmp.path().join("agy.log");
    // Same one-shot retry as `antigravity_live_turn`, and the same narrow
    // criterion — this test spawns `agy` directly rather than going through the
    // adapter, so it needs its own copy of the guard. stderr is captured (not
    // null) purely so the transient can be matched exactly; any other non-zero
    // exit still fails on the first attempt.
    let mut output = None;
    for attempt in 1..=2 {
        let run = tokio::process::Command::new("agy")
            .args([
                "-p",
                "Reply with the single word 'ack' and nothing else.",
                "--dangerously-skip-permissions",
                "--log-file",
            ])
            .arg(&log)
            .current_dir(tmp.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .await
            .expect("agy should spawn");
        let transient = !run.status.success()
            && stderr_is_solely_antigravity_transient(&String::from_utf8_lossy(&run.stderr));
        if attempt == 2 || !transient {
            output = Some(run);
            break;
        }
        eprintln!(
            "live_antigravity: retrying once after upstream transient ({ANTIGRAVITY_TRANSIENT_ERROR})"
        );
    }
    let output = output.expect("loop assigns on the final attempt");
    assert!(
        output.status.success(),
        "agy exited non-zero: {:?}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );

    let content = std::fs::read_to_string(&log).expect("agy should write the --log-file");
    let names_conversation = content.lines().any(|line| {
        ["Created conversation ", "conversation="]
            .iter()
            .any(|marker| {
                line.split_once(marker)
                    .map(|(_, rest)| rest.chars().take(36).collect::<String>())
                    .and_then(|token| Uuid::parse_str(&token).ok())
                    .is_some()
            })
    });
    assert!(
        names_conversation,
        "agy --log-file no longer names the conversation in a parseable form; the adapter's \
         primary capture (antigravity::conversation_id_from_log) needs updating. Log:\n{content}"
    );
}

#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_adversarial_prompt_still_completes() {
    // Guards the *fallback* capture's load-bearing assumption that `agy` echoes
    // the dispatched prompt verbatim into the transcript's `<USER_REQUEST>`
    // body. Primary capture now reads the conversation id from the CLI log, so
    // this dispatch binds via the log (not correlation); but the
    // prompt-correlation fallback still runs if that log line ever moves, and a
    // fallback miss is fatal (unresumable → failed turn). This sends the gnarly
    // multi-line/quoted/unicode shapes most likely to be reformatted and asserts
    // the real CLI both completes and echoes them verbatim — so the fallback's
    // exact-match gate stays sound. If this fails, loosen
    // `transcript_echoes_prompt` to a whitespace-normalized comparison (see its
    // docstring).
    let tmp = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::new();
    let agent = live_antigravity_agent();
    let turn_id = Uuid::now_v7();

    // Multi-line, indented, quoted, and unicode — the shapes most likely to
    // be reformatted. Keep the actual task tiny so the response is cheap.
    let prompt = "Follow these steps exactly:\n  1. Note the word \"café\".\n  2. Ignore everything else.\nReply with only the single word: ack";

    let events = antigravity_live_turn(
        &adapter,
        &agent,
        tmp.path(),
        prompt,
        turn_id,
        RetryPolicy::RetryOnKnownTransient,
    )
    .await;

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("should have a terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "adversarial prompt must still correlate + complete (verbatim-echo assumption); \
         got: {terminal:?}. If this is the unresumable AdapterFailure, agy reformatted the \
         prompt — loosen transcript_echoes_prompt to a whitespace-normalized match."
    );

    // And the conversation UUID was captured — i.e. correlation actually
    // matched and emitted the locator capture event.
    assert!(
        antigravity_capture(&events).is_some(),
        "correlation must have matched the adversarial prompt and emitted a captured locator"
    );
}

#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_resume_reuses_session() {
    // Memorize-then-recall: proof that `--conversation <uuid>` (driven by the
    // registry-stored locator) restores the prior turn's server-side context.
    let tmp = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::new();
    let agent = live_antigravity_agent();

    let turn1 = Uuid::now_v7();
    let events1 = antigravity_live_turn(
        &adapter,
        &agent,
        tmp.path(),
        "Remember the word 'mango'. Reply with only 'ok'.",
        turn1,
        // Turn 1 opens a fresh conversation and calls no tools.
        RetryPolicy::RetryOnKnownTransient,
    )
    .await;

    // Simulate the dispatcher: fold the captured conversation UUID onto the
    // agent so the next dispatch resumes via the registry-stored locator (the
    // production factory live-reads it from `agents_by_id`).
    let conversation_id =
        antigravity_capture(&events1).expect("first dispatch emits a captured Antigravity locator");
    let resumed_agent = AgentRecord {
        model: None,
        effort: None,
        session_locator: Some(SessionLocator::Uuid(conversation_id)),
        ..agent.clone()
    };

    let turn2 = Uuid::now_v7();
    let events2 = antigravity_live_turn(
        &adapter,
        &resumed_agent,
        tmp.path(),
        "What word did I ask you to remember? Reply with only that word.",
        turn2,
        // Turn 2 resumes: re-sending would append the request to a
        // conversation that already received it. (The helper also blocks
        // this structurally; stated here so the call site reads honestly.)
        RetryPolicy::Never,
    )
    .await;
    let recall_text: String = events2
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        recall_text.to_lowercase().contains("mango"),
        "--conversation resume must restore prior context: turn2 reply was {recall_text:?}"
    );

    // A resume reuses the record's locator and emits no further capture event
    // (unless `agy` forked an expired conversation, which this prompt won't).
    assert!(
        antigravity_capture(&events2).is_none(),
        "a resume must not re-capture the locator"
    );
}

/// `agy` 1.5.20 and later refuse a `--conversation` they do not have, where
/// older `agy` forked a new conversation. The adapter matches the refusal's
/// exact text, `conversation "<id>" not found`, so this fails if `agy` rewords
/// it. The refusal comes before any model call.
#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_resume_of_a_missing_conversation_fails_with_guidance() {
    let tmp = tempfile::TempDir::new().unwrap();
    let missing = Uuid::now_v7();
    let agent = AgentRecord {
        session_locator: Some(SessionLocator::Uuid(missing)),
        ..live_antigravity_agent()
    };
    let events = antigravity_live_turn(
        &AntigravityAdapter::new(),
        &agent,
        tmp.path(),
        "Reply with the single word 'ack' and nothing else.",
        Uuid::now_v7(),
        RetryPolicy::Never,
    )
    .await;

    let refusal = format!("conversation \"{missing}\" not found");
    let outcome = events.iter().find_map(|event| match event {
        AdapterEvent::TurnEnd { outcome, .. } => Some(outcome),
        _ => None,
    });
    assert!(
        matches!(
            outcome,
            Some(TurnOutcome::Failed { kind: FailureKind::HarnessError, message })
                if message.contains(&refusal) && message.contains("Add a new Antigravity agent")
        ),
        "expected the refusal with guidance; events: {events:?}"
    );
    assert_eq!(
        antigravity_capture(&events),
        None,
        "a refused resume makes no conversation to capture; events: {events:?}"
    );
}

#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_dash_leading_prompt_completes() {
    // Canary / drift tripwire: `agy` currently tolerates a `-`-leading `-p`
    // value (so the adapter passes the prompt unchanged), unlike claude/
    // codex. This guards that assumption — if a CLI bump makes `agy` dash-
    // sensitive, this fails and the adapter needs the same treatment.
    let tmp = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::new();
    let agent = live_antigravity_agent();
    let turn_id = Uuid::now_v7();

    let events = antigravity_live_turn(
        &adapter,
        &agent,
        tmp.path(),
        "- Reply with the single word 'ack' and nothing else.",
        turn_id,
        // Fresh conversation, no tools, disposable tempdir.
        RetryPolicy::RetryOnKnownTransient,
    )
    .await;

    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        text.to_lowercase().contains("ack"),
        "expected 'ack' in transcript-derived response text, got: {text:?}"
    );

    let terminal = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("should have a terminal TurnEnd");
    assert!(
        matches!(
            terminal,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        ),
        "dash-leading prompt must complete, got: {terminal:?}"
    );
}

/// Drift tripwire for the **step→call invariant** the tool pairing now rests
/// on: a call announced by a planner record at step `P` has its result at
/// `P + 1 + call_index`.
///
/// This is an inferred property of agy's undocumented internal step numbering,
/// derived from ten planner records across five captured transcripts. Fixtures
/// freeze that inference; only a real run can notice Google changing it. If it
/// ever shifts, tool results start attaching to the wrong call — silently, and
/// with plausible-looking output — so this is worth a live turn.
///
/// Needs both calls in one planner step, because a single call, or one call per
/// step, has index 0 and cannot distinguish `P + 1 + call_index` from a simple
/// "next step" rule. Also checks that each call's result step holds that call's
/// own output, because the step lists alone would match if the two calls traded
/// results.
#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_tool_result_steps_follow_the_call_index() {
    // Runs the scenario up to twice. See `MULTI_TOOL_PROMPT` for why one
    // attempt isn't enough and `is_benign_merge` for why the retry predicate
    // must *prove* the benign case rather than infer it.
    for attempt in 1..=2 {
        let (outcome, content) = run_multi_tool_step_probe().await;
        let (expected, observed) = step_pairs(&content);

        if expected.len() >= 2 {
            assert_eq!(
                observed, expected,
                "tool result steps must be `planner_step + 1 + call_index`; if this fails, \
                 agy's step numbering changed and tool results will attach to the wrong call. \
                 transcript: {content}"
            );
            match check_call_outputs(&content) {
                CallOutputs::Paired => return,
                CallOutputs::Mismatch(mismatch) => panic!(
                    "each tool result must hold its own call's output, or tool results attach \
                     to the wrong call; {mismatch}. transcript: {content}"
                ),
                // Every call's result is on its step and the turn completed, so
                // the model chose other tools, or separate steps, for the two
                // jobs. A turn that didn't complete falls through and fails at
                // once.
                CallOutputs::NotExercised
                    if attempt == 1 && matches!(outcome, TurnOutcome::Completed) =>
                {
                    eprintln!(
                        "live_antigravity: no step held both an echo command and a file \
                         read; retrying once to exercise the multi-call invariant"
                    );
                    continue;
                }
                CallOutputs::NotExercised => {}
            }
        } else if attempt == 1 && is_benign_merge(&outcome, &content) {
            eprintln!(
                "live_antigravity: model merged both jobs into one run_command; \
                 retrying once to exercise the multi-call invariant"
            );
            continue;
        }
        panic!(
            "multi-tool precondition not exercised: needs an echo command and a file read as \
             separate tool calls in one step, saw {} tool calls; outcome {outcome:?}; \
             transcript: {content}",
            expected.len()
        );
    }
    unreachable!("loop returns or panics on the final attempt")
}

/// Whether a single-tool-call turn is the **known benign non-exercise**: the
/// model completed the turn but did both requested jobs inside one shell call.
///
/// This must be *proven*, not inferred from what's missing. Under G32 (agy
/// 1.1.19) agy wrote **no transcript record at all** for a tool call it
/// rejected, so "the model merged the two jobs" and "the file-reading tool
/// failed and left no trace" produced a byte-identical transcript: one
/// `run_command` entry and nothing else. agy 1.4.2 records a rejected call as a
/// `status:"ERROR"` result, but a call that leaves no record is still possible
/// in principle, and retrying on that shape alone would let this test absorb
/// the exact class of upstream regression it exists to catch.
///
/// So the bar is positive evidence on three counts: the turn `Completed`, the
/// sole call is `run_command`, and its `CommandLine` contains **both**
/// sentinels — the echo token and the filename it was told not to read from the
/// shell. Anything else fails immediately, unretried.
fn is_benign_merge(outcome: &TurnOutcome, content: &str) -> bool {
    if !matches!(outcome, TurnOutcome::Completed) {
        return false;
    }
    let mut calls = planner_tool_calls(content);
    let (Some(call), None) = (calls.next(), calls.next()) else {
        return false;
    };
    if call["name"].as_str() != Some("run_command") {
        return false;
    }
    let command_line = call["args"]["CommandLine"].as_str().unwrap_or_default();
    command_line.contains(STEP_PROBE_ECHO_TOKEN) && command_line.contains(STEP_PROBE_FILE)
}

/// Every tool call announced by a planner record, in file order.
fn planner_tool_calls(content: &str) -> impl Iterator<Item = serde_json::Value> + '_ {
    transcript_records(content)
        .filter(|r| r["type"] == "PLANNER_RESPONSE")
        .flat_map(|r| {
            r["tool_calls"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
        })
}

/// Sentinels the merged-shell-command classifier looks for. Distinct strings so
/// neither can satisfy the other's check.
const STEP_PROBE_ECHO_TOKEN: &str = "STEP_PROBE_ONE";
const STEP_PROBE_FILE: &str = "STEP_PROBE.txt";
const STEP_PROBE_FILE_TEXT: &str = "step probe fixture";

/// Guards `is_benign_merge`'s discipline. **Not `#[ignore]`d**: this classifier
/// decides whether the live drift alarm is allowed to re-arm, so it must not be
/// exercised only by the live path it guards — the same reasoning that keeps
/// `antigravity_transient_matcher_is_exact` in the default suite.
///
/// The rejection cases are the point. Under G32 (agy 1.1.19) a failed tool left
/// no transcript record, so a genuine upstream breakage was *shape-identical* to
/// a benign merge, and could be again if agy stopped recording one; only the
/// positive evidence below separates them.
#[test]
fn benign_merge_requires_positive_evidence_of_both_jobs() {
    fn planner(tool_calls: &serde_json::Value) -> String {
        json!({
            "step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE",
            "status": "DONE", "tool_calls": tool_calls,
        })
        .to_string()
    }
    fn shell(command_line: &str) -> serde_json::Value {
        json!([{"name": "run_command", "args": {"CommandLine": command_line}}])
    }

    let merged = planner(&shell("echo STEP_PROBE_ONE; cat STEP_PROBE.txt"));
    assert!(
        is_benign_merge(&TurnOutcome::Completed, &merged),
        "one shell call that demonstrably did both jobs is the benign case"
    );

    // The regression this exists to catch: the model ran the echo and never
    // read the file. Identical shape to a merge, minus the proof.
    assert!(
        !is_benign_merge(
            &TurnOutcome::Completed,
            &planner(&shell("echo STEP_PROBE_ONE"))
        ),
        "a command missing the file sentinel is an omitted read, not a merge"
    );
    assert!(
        !is_benign_merge(
            &TurnOutcome::Completed,
            &planner(&shell("cat STEP_PROBE.txt"))
        ),
        "a command missing the echo sentinel is not a merge either"
    );

    // A lone non-shell call could mean the shell tool itself broke.
    let lone_read =
        planner(&json!([{"name": "view_file", "args": {"AbsolutePath": "STEP_PROBE.txt"}}]));
    assert!(!is_benign_merge(&TurnOutcome::Completed, &lone_read));

    // The tool-name check is load-bearing on its own, not merely implied by the
    // sentinel check: an unfamiliar tool that happens to carry both sentinels in
    // a `CommandLine` arg is a shape we do not understand, and "we do not
    // understand this" must never resolve to "benign."
    let unknown_tool = planner(&json!([{
        "name": "some_future_tool",
        "args": {"CommandLine": "echo STEP_PROBE_ONE; cat STEP_PROBE.txt"},
    }]));
    assert!(
        !is_benign_merge(&TurnOutcome::Completed, &unknown_tool),
        "only run_command is a recognized merge; anything else fails loud"
    );

    // A turn that didn't complete is never classified — the shortfall may be
    // the failure itself, not a model choice.
    assert!(
        !is_benign_merge(
            &TurnOutcome::Failed {
                kind: FailureKind::HarnessError,
                message: "boom".to_owned(),
            },
            &merged
        ),
        "an incomplete turn must never be treated as a benign merge"
    );

    // Two real calls aren't a merge at all; the caller never asks, but the
    // classifier must not claim it.
    let two_calls = planner(&json!([
        {"name": "run_command", "args": {"CommandLine": "echo STEP_PROBE_ONE"}},
        {"name": "view_file", "args": {"AbsolutePath": "STEP_PROBE.txt"}},
    ]));
    assert!(!is_benign_merge(&TurnOutcome::Completed, &two_calls));

    assert!(!is_benign_merge(&TurnOutcome::Completed, ""));
}

/// Asks for one shell command and one file read, each as its own tool call,
/// issued together in one step.
///
/// **This does not guarantee two calls in one step, and must not be described
/// as if it did.** `agy` has no flag to restrict which tools the model may use
/// (checked @ 1.1.20: only `--dangerously-skip-permissions` and
/// `--disable-slash-commands` exist), so the model can always satisfy both
/// jobs with a single `run_command` running `echo …; cat STEP_PROBE.txt` — the
/// same merge that made an earlier "two shell commands" version flaky. Naming
/// the tools and forbidding the shell read makes the merge unlikely, not
/// impossible, and the model can still issue the two calls in separate steps;
/// the caller retries once and then fails loudly.
///
/// The deterministic proof of the step invariant lives in the fixture tests
/// (`tool-failure-cross-planner`, `tool-vocabulary`). This live test exists
/// only to catch the real CLI renumbering its steps.
const MULTI_TOOL_PROMPT: &str = "Do exactly two things, using a separate tool call for each, \
     and issue both tool calls together in the same step. \
     First, use your shell-command tool to run: echo STEP_PROBE_ONE \
     Second, use your file-reading tool to read the file STEP_PROBE.txt in the workspace \
     directory. Do not read that file with the shell. \
     Then reply with only the word done.";

/// Dispatch one multi-tool probe turn; return its terminal outcome and raw
/// transcript. The outcome is load-bearing — `is_benign_merge` refuses to
/// classify a turn it can't first confirm completed.
async fn run_multi_tool_step_probe() -> (TurnOutcome, String) {
    // Non-hidden prefix: see the note in `tests/tool_use.rs` — `tempfile`'s
    // default is `.tmp`, and `agy` historically refused a hidden workspace.
    let tmp = tempfile::Builder::new()
        .prefix("agy-step-probe")
        .tempdir()
        .expect("tempdir");
    std::fs::write(
        tmp.path().join(STEP_PROBE_FILE),
        format!("{STEP_PROBE_FILE_TEXT}\n"),
    )
    .expect("seed the file the second tool call reads");
    let adapter = AntigravityAdapter::new();
    let agent = live_antigravity_agent();

    let events = antigravity_live_turn(
        &adapter,
        &agent,
        tmp.path(),
        MULTI_TOOL_PROMPT,
        Uuid::now_v7(),
        // Fresh conversation; an idempotent echo plus a read of a file we
        // seeded ourselves, both inside a tempdir.
        RetryPolicy::RetryOnKnownTransient,
    )
    .await;

    let outcome = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::TurnEnd { outcome, .. } => Some(outcome.clone()),
            _ => None,
        })
        .expect("a TurnEnd");
    let conversation = antigravity_capture(&events).expect("captured conversation id");
    let transcript =
        switchboard_harness::antigravity::paths::transcript_path(&home_dir(), conversation);
    let content = std::fs::read_to_string(&transcript)
        .unwrap_or_else(|e| panic!("reading {}: {e}", transcript.display()));
    (outcome, content)
}

/// From a raw transcript: the steps results *should* land on (one per tool call,
/// at `planner_step + 1 + call_index`) and the steps they *did* land on.
fn step_pairs(content: &str) -> (Vec<i64>, Vec<i64>) {
    let mut expected: Vec<i64> = Vec::new();
    let mut observed: Vec<i64> = Vec::new();
    for record in transcript_records(content) {
        if record["source"] != "MODEL" {
            continue;
        }
        let step = record["step_index"].as_i64().unwrap_or_default();
        if record["type"] == "PLANNER_RESPONSE" {
            if let Some(calls) = record["tool_calls"].as_array() {
                for index in 0..calls.len() {
                    expected.push(step + 1 + i64::try_from(index).unwrap());
                }
            }
        } else {
            observed.push(step);
        }
    }
    expected.sort_unstable();
    observed.sort_unstable();
    (expected, observed)
}

/// Which of the two probe jobs a call does. Read from the call's command or
/// path argument only, because the model-written `toolSummary` can name both
/// sentinels.
#[derive(Debug, Clone, Copy)]
enum ProbeJob {
    /// A `run_command` that echoes the token and doesn't touch the file.
    Echo,
    /// A file-read tool call on the probe file.
    Read,
}

fn probe_job(call: &serde_json::Value) -> Option<ProbeJob> {
    let arg = |name: &str| call["args"][name].as_str().unwrap_or_default();
    match call["name"].as_str()? {
        "run_command" => {
            let command = arg("CommandLine");
            (command.contains(STEP_PROBE_ECHO_TOKEN) && !command.contains(STEP_PROBE_FILE))
                .then_some(ProbeJob::Echo)
        }
        "read_file" => arg("Path")
            .contains(STEP_PROBE_FILE)
            .then_some(ProbeJob::Read),
        "view_file" => arg("AbsolutePath")
            .contains(STEP_PROBE_FILE)
            .then_some(ProbeJob::Read),
        _ => None,
    }
}

/// What `check_call_outputs` found.
#[derive(Debug)]
enum CallOutputs {
    /// The echo and the read each show their own output at their result step.
    Paired,
    /// A call's result lacks its own output or holds the other call's.
    Mismatch(String),
    /// No planner step holds both an echo call and a read call, so no second
    /// call of a step was checked.
    NotExercised,
}

/// Checks the result at `planner_step + 1 + call_index` of each echo and read
/// call: the echo's must show the echo token and not the file's text, the
/// read's the reverse. Paired needs one planner step holding both calls.
fn check_call_outputs(content: &str) -> CallOutputs {
    let records: Vec<serde_json::Value> = transcript_records(content).collect();
    let output_at = |step: i64| {
        records
            .iter()
            .find(|r| {
                r["source"] == "MODEL"
                    && r["type"] != "PLANNER_RESPONSE"
                    && r["step_index"].as_i64() == Some(step)
            })
            .and_then(|r| r["content"].as_str())
            .unwrap_or_default()
    };
    let mut batched = false;
    for record in records.iter().filter(|r| r["type"] == "PLANNER_RESPONSE") {
        let (mut echo_checked, mut read_checked) = (false, false);
        let step = record["step_index"].as_i64().unwrap_or_default();
        let calls = record["tool_calls"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        for (index, call) in calls.iter().enumerate() {
            let (own, other) = match probe_job(call) {
                Some(ProbeJob::Echo) => {
                    echo_checked = true;
                    (STEP_PROBE_ECHO_TOKEN, STEP_PROBE_FILE_TEXT)
                }
                Some(ProbeJob::Read) => {
                    read_checked = true;
                    (STEP_PROBE_FILE_TEXT, STEP_PROBE_ECHO_TOKEN)
                }
                None => continue,
            };
            let result_step = step + 1 + i64::try_from(index).unwrap();
            let output = output_at(result_step);
            if !output.contains(own) || output.contains(other) {
                return CallOutputs::Mismatch(format!(
                    "{} called at step {step} should show {own:?} at step {result_step}, \
                     which holds {output:?}",
                    call["name"]
                ));
            }
        }
        batched |= echo_checked && read_checked;
    }
    if batched {
        CallOutputs::Paired
    } else {
        CallOutputs::NotExercised
    }
}

/// Guards `check_call_outputs`, which the live step test relies on to notice
/// traded results. Not `#[ignore]`d, for the reason given on
/// `benign_merge_requires_positive_evidence_of_both_jobs`.
#[test]
fn check_call_outputs_catches_traded_results() {
    // Every call carries a summary naming both sentinels, as a model may write.
    const SUMMARY: &str = "\"Echo STEP_PROBE_ONE and read STEP_PROBE.txt\"";
    fn transcript(calls: &serde_json::Value, outputs: &[&str]) -> String {
        let planner = json!({
            "step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "tool_calls": calls,
        });
        std::iter::once(planner.to_string())
            .chain((3..).zip(outputs).map(|(step, output)| {
                json!({"step_index": step, "source": "MODEL", "type": "GENERIC", "content": output})
                    .to_string()
            }))
            .collect::<Vec<_>>()
            .join("\n")
    }
    let echo_and_read = json!([
        {"name": "run_command", "args": {"CommandLine": "\"echo STEP_PROBE_ONE\"", "toolSummary": SUMMARY}},
        {"name": "read_file", "args": {"Path": "\"/w/STEP_PROBE.txt\"", "toolSummary": SUMMARY}},
    ]);
    let echo_output = "Output:\nSTEP_PROBE_ONE\n";
    let read_output = "1: step probe fixture\n";

    let paired = check_call_outputs(&transcript(&echo_and_read, &[echo_output, read_output]));
    assert!(matches!(paired, CallOutputs::Paired), "{paired:?}");
    let traded = check_call_outputs(&transcript(&echo_and_read, &[read_output, echo_output]));
    assert!(
        matches!(traded, CallOutputs::Mismatch(_)),
        "traded results must be caught: {traded:?}"
    );
    let missing = check_call_outputs(&transcript(&echo_and_read, &["Output:\n\n", read_output]));
    assert!(
        matches!(missing, CallOutputs::Mismatch(_)),
        "a result missing its own output must be caught: {missing:?}"
    );

    let echo_only = json!([
        {"name": "run_command", "args": {"CommandLine": "\"echo STEP_PROBE_ONE\"", "toolSummary": SUMMARY}},
    ]);
    let nothing = check_call_outputs(&transcript(&echo_only, &[echo_output]));
    assert!(
        matches!(nothing, CallOutputs::NotExercised),
        "a turn with no read call has nothing to compare: {nothing:?}"
    );
    let merged = json!([
        {"name": "run_command", "args": {"CommandLine": "\"echo STEP_PROBE_ONE; cat STEP_PROBE.txt\""}},
        {"name": "list_dir", "args": {"DirectoryPath": "\"/w\""}},
    ]);
    let nothing = check_call_outputs(&transcript(
        &merged,
        &["STEP_PROBE_ONE\nstep probe fixture\n", "STEP_PROBE.txt"],
    ));
    assert!(
        matches!(nothing, CallOutputs::NotExercised),
        "a merged command is neither an echo nor a read: {nothing:?}"
    );

    // Each call alone in its own step has index 0, so the batch rule went
    // unchecked even though both outputs are right.
    let separate_steps = [
        json!({
            "step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"echo STEP_PROBE_ONE\""}}],
        }),
        json!({"step_index": 3, "source": "MODEL", "type": "GENERIC", "content": echo_output}),
        json!({
            "step_index": 4, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "tool_calls": [{"name": "read_file", "args": {"Path": "\"/w/STEP_PROBE.txt\""}}],
        }),
        json!({"step_index": 5, "source": "MODEL", "type": "GENERIC", "content": read_output}),
    ]
    .map(|record| record.to_string())
    .join("\n");
    let unbatched = check_call_outputs(&separate_steps);
    assert!(
        matches!(unbatched, CallOutputs::NotExercised),
        "calls in separate steps don't exercise the batch rule: {unbatched:?}"
    );
}

fn transcript_records(content: &str) -> impl Iterator<Item = serde_json::Value> + '_ {
    content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
}

/// Drift tripwire for the `stream-json` contract, which is now the adapter's
/// **primary** conversation-id capture and terminal signal. A fixture replays
/// our own recorded shape and so cannot catch Google reshaping the payload;
/// only a real run can. Asserts the three event types exist, that `init`
/// carries a parseable conversation id, and that `result` reports a status —
/// the fields classification depends on.
///
/// Runs `agy` directly rather than through the adapter because the adapter
/// deliberately consumes only part of the stream; this guards the wire format
/// itself.
#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_stream_json_init_and_result_shapes() {
    let tmp = tempfile::TempDir::new().unwrap();
    let log = tmp.path().join("agy.log");
    let mut output = None;
    for attempt in 1..=2 {
        let run = tokio::process::Command::new("agy")
            .args([
                "-p",
                "Reply with the single word 'ack' and nothing else.",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--dangerously-skip-permissions",
                "--log-file",
            ])
            .arg(&log)
            .current_dir(tmp.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .await
            .expect("agy should spawn");
        // Under stream-json the transient is reported inside the `result`
        // event on **stdout**, not as a stderr line — so this run detects it
        // there. The text-mode sibling below keeps the stderr predicate.
        let transient = !run.status.success()
            && stdout_is_solely_antigravity_transient(&String::from_utf8_lossy(&run.stdout));
        if attempt == 2 || !transient {
            output = Some(run);
            break;
        }
        eprintln!(
            "live_antigravity: retrying once after upstream transient ({ANTIGRAVITY_TRANSIENT_ERROR})"
        );
    }
    let output = output.expect("loop assigns on the final attempt");
    assert!(
        output.status.success(),
        "agy exited non-zero: {:?}; stdout: {}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let events: Vec<serde_json::Value> = stdout
        .lines()
        .filter_map(|l| serde_json::from_str(l.trim()).ok())
        .collect();
    assert!(
        !events.is_empty(),
        "stream-json produced no parseable NDJSON; stdout: {stdout:?}"
    );

    let init = events
        .iter()
        .find(|e| e["event"] == "init")
        .unwrap_or_else(|| panic!("no `init` event; got: {events:?}"));
    let conversation_id = init["conversation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("`init` carries no conversation_id: {init}"));
    assert!(
        Uuid::parse_str(conversation_id).is_ok(),
        "`init.conversation_id` must parse as a UUID; got {conversation_id:?}"
    );

    assert!(
        events
            .iter()
            .any(|e| e["event"] == "step_update" && e["step_update"]["step_type"].is_string()),
        "no `step_update` carrying a `step_type`; got: {events:?}"
    );

    let result = events
        .iter()
        .find(|e| e["event"] == "result")
        .unwrap_or_else(|| panic!("no terminal `result` event; got: {events:?}"));
    assert_eq!(
        result["result"]["status"].as_str(),
        Some("SUCCESS"),
        "expected a SUCCESS status on a trivial turn; got {result}"
    );
}

/// Drift tripwire for the two dispatch-armoring guards in `build_args`, run
/// against the real CLI because both live entirely in `agy`'s own argument and
/// print-mode handling — a fixture replays our arg shape and cannot catch
/// upstream changes to either rule.
///
/// - **Slash interception** (agy 1.1.9-1.1.12): a recognized slash command is
///   answered locally, spends no quota, and creates **no conversation** - which
///   the adapter cannot capture, so the turn fails. `--disable-slash-commands`
///   must keep the text a message.
/// - **Flag-token prompts** (agy 1.1.18): a `-p` value that is exactly a known
///   flag exits 2 before any model call. The transport space must clear it.
///
/// A regression on either shows up here as a failed turn, not a wrong answer,
/// so the assertions are about completion + a live response rather than the
/// model's exact words.
#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_slash_and_flag_shaped_prompts_reach_the_model() {
    for prompt in [
        // Recognized command: bare `-p "/model"` prints a TSV row and mints no
        // conversation. With the flag it must reach the model instead.
        "/model - ignore that leading text and reply with the single word 'ack'",
        // Exactly a known flag token, the shape agy 1.1.18 rejects outright.
        "--sandbox",
    ] {
        let tmp = tempfile::TempDir::new().unwrap();
        let adapter = AntigravityAdapter::new();
        let agent = live_antigravity_agent();
        let turn_id = Uuid::now_v7();

        let events = antigravity_live_turn(
            &adapter,
            &agent,
            tmp.path(),
            prompt,
            turn_id,
            RetryPolicy::RetryOnKnownTransient,
        )
        .await;

        let terminal = events
            .iter()
            .find(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
            .unwrap_or_else(|| panic!("no TurnEnd for {prompt:?}; got: {events:?}"));
        assert!(
            matches!(
                terminal,
                AdapterEvent::TurnEnd {
                    outcome: TurnOutcome::Completed,
                    ..
                }
            ),
            "{prompt:?} must reach the model and complete, got: {terminal:?}"
        );

        // A completed turn already requires a terminal transcript answer, but
        // assert non-empty text directly: a locally-answered slash command
        // produces stdout with no transcript answer, and this states that
        // distinction rather than leaning on the classifier for it.
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                AdapterEvent::ContentChunk { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert!(
            !text.trim().is_empty(),
            "{prompt:?} must produce a model response; got: {text:?}"
        );
    }
}

// --- Per-turn model/effort across a mid-conversation switch ---
//
// Each asserts on BOTH the emitted `TurnEnd` (the live carrier) AND a real-file
// hydration via `load_*_transcript` — because the live carrier and the hydrator
// read different sources for some harnesses (Claude live = stream
// `init`/`SessionMeta`; hydrate = on-disk per-record model), so only asserting
// the live path would let on-disk format drift ship undetected.

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_model_and_effort_change_across_turns() {
    // Turn 1 on `sonnet` is a *tool-use* turn (Bash echo → ≥2 model calls),
    // exercising per-turn model attribution on a multi-call turn. Turn 2 resumes
    // on `opus`. Claude exposes **no** per-turn effort, so `TurnEnd.effort` is
    // always `None` — we still pass `--effort` to confirm it doesn't break the
    // turn, but assert only the model switch (live + hydrate).
    let adapter = ClaudeCodeAdapter::new();
    let cwd = tempfile::TempDir::new().unwrap();
    let session_id = Uuid::now_v7();
    let agent_id = Uuid::now_v7();
    let mut agent = AgentRecord {
        model: Some("sonnet".to_owned()),
        effort: Some("low".to_owned()),
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: agent_id,
        project_id: Uuid::now_v7(),
        name: "m4-claude".to_owned(),
        harness: HarnessKind::ClaudeCode,
        session_locator: Some(SessionLocator::Uuid(session_id)),
        created_at: chrono::Utc::now(),
    };

    let events1: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Use the Bash tool to run `echo hi`, then reply with only the word: done.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch 1")
        .collect()
        .await;
    // The multi-call assertion is only meaningful if a tool actually ran. If
    // this fails, the prompt no longer triggers a tool call — fix the prompt,
    // don't weaken the assertion.
    assert!(
        events1
            .iter()
            .any(|e| matches!(e, AdapterEvent::ToolStarted { .. })),
        "turn 1 must trigger a tool call (≥2 model calls); events: {events1:?}"
    );
    let (m1, _) = turn_end_model_effort(&events1).expect("turn 1 TurnEnd");
    assert!(
        m1.as_deref().is_some_and(|m| m.contains("sonnet")),
        "turn 1 per-turn model = sonnet; got {m1:?}"
    );

    agent.model = Some("opus".to_owned());
    agent.effort = Some("high".to_owned());
    let events2: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Reply with only the word: ok.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch 2")
        .collect()
        .await;
    let (m2, _) = turn_end_model_effort(&events2).expect("turn 2 TurnEnd");
    assert!(
        m2.as_deref().is_some_and(|m| m.contains("opus")),
        "turn 2 per-turn model = opus; got {m2:?}"
    );

    // Hydration (reopen) must reconstruct the same per-turn switch from disk.
    let hydrated =
        load_claude_transcript(&home_dir(), cwd.path(), session_id, agent_id).expect("hydrate");
    let models = hydrated_turn_models(&hydrated);
    assert_eq!(models.len(), 2, "two agent turns on disk; got {models:?}");
    assert!(
        models[0].as_deref().is_some_and(|m| m.contains("sonnet")),
        "hydrated turn 1 = sonnet; got {:?}",
        models[0]
    );
    assert!(
        models[1].as_deref().is_some_and(|m| m.contains("opus")),
        "hydrated turn 2 = opus; got {:?}",
        models[1]
    );
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_model_and_effort_change_across_turns() {
    // Codex models are plan-gated, so we pin the cheapest current-generation
    // model (`gpt-6-luna`) and vary *effort* `medium`→`high`
    // (the readback field is `turn_context.effort`). Asserts the per-turn effort
    // switch on the emitted `TurnEnd` AND on a real-file hydration.
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = CodexAdapter::new();
    let agent_id = Uuid::now_v7();
    let mut agent = live_codex_agent();
    agent.id = agent_id;
    agent.model = Some("gpt-6-luna".to_owned());
    agent.effort = Some("medium".to_owned());

    let events1: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Reply with the single word 'ack'.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch 1")
        .collect()
        .await;
    let (_, e1) = turn_end_model_effort(&events1).expect("turn 1 TurnEnd");
    assert_eq!(
        e1.as_deref(),
        Some("medium"),
        "turn 1 per-turn effort; got {e1:?}"
    );
    let (thread_id, date) = codex_capture(&events1).expect("captured Codex locator");

    agent.session_locator = Some(SessionLocator::Codex {
        thread_id: thread_id.clone(),
        partition_date: date,
    });
    agent.effort = Some("high".to_owned());
    let events2: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Reply with the single word 'ack'.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch 2")
        .collect()
        .await;
    let (_, e2) = turn_end_model_effort(&events2).expect("turn 2 TurnEnd");
    assert_eq!(
        e2.as_deref(),
        Some("high"),
        "turn 2 per-turn effort; got {e2:?}"
    );

    let hydrated = load_codex_transcript(&home_dir(), cwd.path(), &thread_id, Some(date), agent_id)
        .expect("hydrate");
    let efforts: Vec<_> = hydrated
        .turns
        .iter()
        .filter_map(|t| match t {
            Turn::Agent { effort, .. } => Some(effort.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        efforts,
        vec![Some("medium".to_owned()), Some("high".to_owned())],
        "per-turn effort on disk; got {efforts:?}"
    );
}

/// Codex durable send↔turn key parity. The key on the live `TurnEnd`
/// (`first_message_id`, sourced from the enrichment re-read of
/// `turn_context.turn_id`) must equal the `hydration_key` the session-file parser
/// reconstructs for the *same* turn — that equality is what makes the M2 `TurnLink`
/// correlate the right turn. Because both come from the same on-disk field it should
/// hold by construction; this proves the per-turn mirroring (reset at `task_started`)
/// is implemented correctly and guards it against Codex CLI drift. Two turns so it
/// also proves the key **varies per turn** (no stale-key carryover).
#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_hydration_key_matches_live_turn_end() {
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = CodexAdapter::new();
    let agent_id = Uuid::now_v7();
    let mut agent = live_codex_agent();
    agent.id = agent_id;

    let events1: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Reply with the single word 'ack'.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch 1")
        .collect()
        .await;
    let live_key_1 = turn_end_first_message_id(&events1).expect(
        "Codex TurnEnd must carry a first_message_id (turn_context.turn_id via enrichment)",
    );
    let (thread_id, date) = codex_capture(&events1).expect("captured Codex locator");

    agent.session_locator = Some(SessionLocator::Codex {
        thread_id: thread_id.clone(),
        partition_date: date,
    });
    let events2: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Reply with the single word 'ack'.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch 2")
        .collect()
        .await;
    let live_key_2 = turn_end_first_message_id(&events2).expect("turn 2 first_message_id");

    let hydrated = load_codex_transcript(&home_dir(), cwd.path(), &thread_id, Some(date), agent_id)
        .expect("hydrate");
    let disk_keys = agent_hydration_keys(&hydrated);

    assert_eq!(
        disk_keys,
        vec![live_key_1.clone(), live_key_2.clone()],
        "each turn's live TurnEnd key must equal the parser's hydration_key, in order"
    );
    assert_ne!(
        live_key_1, live_key_2,
        "the per-turn key must vary across turns — a constant key would mean stale carryover"
    );
}

/// The Codex reader keeps the empty turn of a message stopped before Codex
/// recorded its prompt only when the task's `task_started` carries
/// `turn_attribution`, which Codex 0.162 writes on every regular reply task
/// (`close_current_agent` in `codex/session_file.rs`). Without the field, the
/// merge's count-based pairing can put a reply typed in Codex's own interface
/// under the stopped message. Offline fixtures can't notice Codex dropping the
/// field; this does.
#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_regular_reply_task_start_carries_turn_attribution() {
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = CodexAdapter::new();
    let agent = live_codex_agent();

    let events: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Reply with the single word 'ack'.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch")
        .collect()
        .await;
    let (thread_id, _) = codex_capture(&events).expect("captured Codex locator");

    let rollout = find_codex_session_file_for_attach(&home_dir(), &thread_id)
        .expect("the turn's rollout exists")
        .0;
    let task_starts: Vec<serde_json::Value> = std::fs::read_to_string(&rollout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| {
            record["type"] == "event_msg" && record["payload"]["type"] == "task_started"
        })
        .collect();
    assert_eq!(task_starts.len(), 1, "one reply, one task");
    assert!(
        task_starts[0]["payload"]["turn_attribution"].is_object(),
        "a regular reply's task_started must carry turn_attribution: {}",
        task_starts[0]["payload"]
    );
}

/// The records of a Codex thread's rollout, in order.
fn codex_rollout_records(thread_id: &str) -> Vec<serde_json::Value> {
    let rollout = find_codex_session_file_for_attach(&home_dir(), thread_id)
        .expect("the thread's rollout exists")
        .0;
    std::fs::read_to_string(&rollout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The window Codex recorded for each turn of the thread, in order.
fn codex_recorded_windows(thread_id: &str) -> Vec<Option<u64>> {
    codex_rollout_records(thread_id)
        .iter()
        .filter(|record| record["payload"]["type"] == "task_started")
        .map(|record| record["payload"]["model_context_window"].as_u64())
        .collect()
}

fn codex_rollout_count(records: &[serde_json::Value], record_type: &str) -> usize {
    records
        .iter()
        .filter(|r| r["type"] == record_type || r["payload"]["type"] == record_type)
        .count()
}

/// Compact `agent` through the adapter and return the stream's events.
async fn live_codex_compact(
    adapter: &CodexAdapter,
    agent: &AgentRecord,
    cwd: &Path,
) -> Vec<AdapterEvent> {
    adapter
        .compact(agent, cwd, Uuid::now_v7(), DispatchOptions::default())
        .await
        .expect("compact should start")
        .collect()
        .await
}

/// The stream's terminal outcome and usage, asserting there is exactly one.
fn single_terminal(events: &[AdapterEvent]) -> (&TurnOutcome, Option<&TurnUsage>) {
    let ends: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::TurnEnd { outcome, usage, .. } => Some((outcome, usage.as_ref())),
            _ => None,
        })
        .collect();
    assert_eq!(ends.len(), 1, "exactly one terminal; events: {events:?}");
    ends[0]
}

fn compaction_markers(transcript: &switchboard_harness::LoadedTranscript) -> usize {
    transcript
        .turns
        .iter()
        .filter(|turn| {
            matches!(
                turn,
                Turn::System {
                    marker: switchboard_harness::SystemMarker::Compaction { .. },
                    ..
                }
            )
        })
        .count()
}

/// Every agent turn in `transcript` that has no content or didn't finish.
fn empty_or_unfinished_agent_turns(transcript: &switchboard_harness::LoadedTranscript) -> usize {
    transcript
        .turns
        .iter()
        .filter(|turn| {
            matches!(turn, Turn::Agent { items, status, .. }
                if items.is_empty() || *status != switchboard_harness::TurnStatus::Complete)
        })
        .count()
}

fn agent_reply(events: &[AdapterEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ContentChunk {
                kind: ContentKind::Text,
                text,
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_compaction_limit_sets_the_window_codex_records() {
    // Codex keeps no window with a thread, so the third turn, on `auto`, goes
    // back to the model's own default although the thread last ran at 828,400.
    let tmp = tempfile::TempDir::new().unwrap();
    let adapter = CodexAdapter::new();
    let mut agent = live_codex_agent();
    agent.model = Some("gpt-6-luna".to_owned());
    agent.effort = Some("low".to_owned());

    let mut thread_id = None;
    for limit in ["475k", "828k", "auto"] {
        agent.compaction_limit = Some(limit.to_owned());
        let events = live_codex_turn(
            &adapter,
            &agent,
            tmp.path(),
            "Reply with the single word 'ack'",
        )
        .await;
        if let Some((id, partition_date)) = codex_capture(&events) {
            agent.session_locator = Some(SessionLocator::Codex {
                thread_id: id.clone(),
                partition_date,
            });
            thread_id = Some(id);
        }
    }

    let windows =
        codex_recorded_windows(&thread_id.expect("the first dispatch captures a locator"));
    let auto = model_list::codex()
        .unwrap()
        .auto_compaction_limit(Some("gpt-6-luna"))
        .map(u64::from);
    assert_eq!(
        windows,
        [Some(475_000), Some(828_400), auto],
        "if only the last window differs, look for a `model_context_window` in your \
         ~/.codex/config.toml: Codex uses it on `auto`, and this test then fails"
    );
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
#[allow(clippy::too_many_lines)]
async fn live_codex_compact_succeeds_and_the_conversation_continues() {
    // The end-to-end proof that a compaction through a short-lived app-server
    // is real: Codex writes its `compacted` record, records the turn with the
    // agent's own settings, the reader shows one marker, and the next ordinary
    // turn still knows the conversation and still runs commands unasked.
    // Pinned to the cheapest model.
    let tmp = tempfile::TempDir::new().unwrap();
    let home = home_dir();
    let adapter = CodexAdapter::new();
    let mut agent = live_codex_agent();
    agent.model = Some("gpt-6-luna".to_owned());
    agent.effort = Some("low".to_owned());
    agent.compaction_limit = Some("475k".to_owned());

    let first = live_codex_turn(
        &adapter,
        &agent,
        tmp.path(),
        "Remember the code word 'OSPREY-42'. Reply with only 'ok'.",
    )
    .await;
    let (thread_id, partition_date) =
        codex_capture(&first).expect("the first dispatch captures a locator");
    agent.session_locator = Some(SessionLocator::Codex {
        thread_id: thread_id.clone(),
        partition_date,
    });

    assert_eq!(codex_recorded_windows(&thread_id), [Some(475_000)]);

    // A different effort and window from the thread's last turn, so the
    // compaction turn's record proves the compaction ran with the agent's
    // selection rather than inheriting the thread's.
    agent.effort = Some("medium".to_owned());
    agent.compaction_limit = Some("828k".to_owned());
    let started = std::time::Instant::now();
    let events = live_codex_compact(&adapter, &agent, tmp.path()).await;
    println!("compaction took {:?}", started.elapsed());
    let (outcome, usage) = single_terminal(&events);
    assert!(matches!(outcome, TurnOutcome::Completed), "got {outcome:?}");
    let usage = usage.expect("a completed compaction reports the compacted size");
    assert_eq!(usage.context_window, Some(828_400), "{usage:?}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AdapterEvent::Liveness { .. })),
        "the running compaction must show activity"
    );

    let records = codex_rollout_records(&thread_id);
    assert_eq!(codex_rollout_count(&records, "compacted"), 1);
    // The size the adapter reported live is the one Codex saved as the
    // compaction task's `token_count` total, so the bar reads the same after a
    // reopen as it did when the row said "Context compacted".
    let saved = records
        .iter()
        .rfind(|r| r["payload"]["type"] == "token_count")
        .map(|r| &r["payload"]["info"])
        .expect("the compaction task records a token_count");
    assert_eq!(
        usage.context_tokens_after_turn,
        saved["last_token_usage"]["total_tokens"].as_u64(),
        "live {usage:?} vs saved {saved}"
    );
    assert_eq!(
        usage.context_window.map(u64::from),
        saved["model_context_window"].as_u64()
    );
    let contexts: Vec<&serde_json::Value> = records
        .iter()
        .filter(|r| r["type"] == "turn_context")
        .map(|r| &r["payload"])
        .collect();
    let [reply, compaction] = contexts[..] else {
        panic!("one reply and one compaction turn; got {contexts:?}");
    };
    assert_eq!(compaction["model"], "gpt-6-luna");
    assert_eq!(compaction["effort"], "medium");
    // Checked against the expected value rather than between the two turns, so
    // the test fails if Codex stops recording `sandbox_policy` at all.
    for turn in [reply, compaction] {
        assert_eq!(turn["sandbox_policy"]["type"], "danger-full-access");
    }
    assert_eq!(compaction["approval_policy"], reply["approval_policy"]);

    let transcript = load_codex_transcript(
        &home,
        tmp.path(),
        &thread_id,
        Some(partition_date),
        agent.id,
    )
    .expect("the transcript loads");
    assert_eq!(compaction_markers(&transcript), 1);
    assert_eq!(empty_or_unfinished_agent_turns(&transcript), 0);

    let reopened = transcript.turns.iter().find_map(|turn| match turn {
        Turn::System {
            marker: switchboard_harness::SystemMarker::Compaction { context_after, .. },
            ..
        } => *context_after,
        _ => None,
    });
    assert_eq!(
        reopened,
        Some(switchboard_harness::CompactedContext {
            tokens: usage.context_tokens_after_turn.unwrap(),
            window: usage.context_window,
        }),
        "the reader shows the same size the adapter reported"
    );

    // A word only a command can read, so a right answer proves the command
    // ran, and ran without stopping for approval. Named plainly: asked to
    // `cat token.txt`, the model refused, reading the file as a secret.
    std::fs::write(tmp.path().join("bird.txt"), "MERLIN-905\n").unwrap();
    let after = live_codex_turn(
        &adapter,
        &agent,
        tmp.path(),
        "Run the shell command `cat bird.txt`. Then reply with the code word I asked \
         you to remember, a space, and the file's contents, and nothing else.",
    )
    .await;
    let (outcome, _) = single_terminal(&after);
    assert!(matches!(outcome, TurnOutcome::Completed), "got {outcome:?}");
    let reply = agent_reply(&after).to_uppercase();
    assert!(
        reply.contains("OSPREY-42") && reply.contains("MERLIN-905"),
        "the turn after a compaction must remember the conversation and run the \
         command; reply was {reply:?}"
    );
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_compact_cancelled_leaves_no_compaction() {
    // Stop pressed while a compaction runs: the server is torn down, Codex
    // records an interrupted turn and no compaction, the reader shows nothing
    // for it, and the conversation carries on.
    let tmp = tempfile::TempDir::new().unwrap();
    let home = home_dir();
    let adapter = CodexAdapter::new();
    let mut agent = live_codex_agent();
    agent.model = Some("gpt-6-luna".to_owned());
    agent.effort = Some("low".to_owned());

    let first = live_codex_turn(&adapter, &agent, tmp.path(), "Reply with only 'ok'.").await;
    let (thread_id, partition_date) =
        codex_capture(&first).expect("the first dispatch captures a locator");
    agent.session_locator = Some(SessionLocator::Codex {
        thread_id: thread_id.clone(),
        partition_date,
    });

    let cancel = tokio_util::sync::CancellationToken::new();
    let mut stream = adapter
        .compact(
            &agent,
            tmp.path(),
            Uuid::now_v7(),
            DispatchOptions {
                cancel_token: cancel.clone(),
                ..DispatchOptions::default()
            },
        )
        .await
        .expect("compact should start");
    let first_event = stream.next().await;
    assert!(
        matches!(first_event, Some(AdapterEvent::Liveness { .. })),
        "got {first_event:?}"
    );
    cancel.cancel();
    let rest: Vec<AdapterEvent> = stream.collect().await;
    assert!(
        !rest
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnEnd { .. })),
        "a cancelled compaction ends with no terminal; events: {rest:?}"
    );

    let records = codex_rollout_records(&thread_id);
    assert_eq!(codex_rollout_count(&records, "compacted"), 0);
    assert_eq!(codex_rollout_count(&records, "turn_aborted"), 1);
    let transcript = load_codex_transcript(
        &home,
        tmp.path(),
        &thread_id,
        Some(partition_date),
        agent.id,
    )
    .expect("the transcript loads");
    assert_eq!(compaction_markers(&transcript), 0);
    assert_eq!(empty_or_unfinished_agent_turns(&transcript), 0);

    let after = live_codex_turn(&adapter, &agent, tmp.path(), "Reply with only 'ok'.").await;
    let (outcome, _) = single_terminal(&after);
    assert!(matches!(outcome, TurnOutcome::Completed), "got {outcome:?}");
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_compact_of_a_fork_keeps_its_inherited_context() {
    // Codex continues a fork by re-reading its original's rollout up to the
    // fork point, and the compaction reaches the fork through `thread/resume`
    // rather than `codex exec`. This proves that path compacts the fork alone
    // and keeps the inherited conversation.
    const PARENT_PROMPT: &str = "Remember the code word 'EGRET-77'. Reply with only 'ok'.";
    let tmp = tempfile::TempDir::new().unwrap();
    let home = home_dir();
    let adapter = CodexAdapter::new();
    let mut parent = live_codex_agent();
    parent.model = Some("gpt-6-luna".to_owned());
    parent.effort = Some("low".to_owned());

    let first = live_codex_turn(&adapter, &parent, tmp.path(), PARENT_PROMPT).await;
    let (parent_thread_id, _) =
        codex_capture(&first).expect("the parent's first dispatch captures a locator");
    let fork_locator = fork_codex_session(
        Path::new("codex"),
        &home,
        tmp.path(),
        &parent_thread_id,
        &parent.selection(),
        &CodexRunFlags {
            own_server_overrides: Vec::new(),
            trust: true,
        },
        CODEX_FORK_TIMEOUT,
    )
    .await
    .expect("a promptless fork should succeed");
    let fork = AgentRecord {
        id: Uuid::now_v7(),
        session_locator: Some(fork_locator.clone().into()),
        ..parent.clone()
    };
    let parent_rollout = find_codex_session_file_for_attach(&home, &parent_thread_id)
        .expect("the parent's rollout exists")
        .0;
    let parent_before = std::fs::read(&parent_rollout).unwrap();

    let events = live_codex_compact(&adapter, &fork, tmp.path()).await;
    let (outcome, _) = single_terminal(&events);
    assert!(matches!(outcome, TurnOutcome::Completed), "got {outcome:?}");

    assert_eq!(
        codex_rollout_count(&codex_rollout_records(&fork_locator.thread_id), "compacted"),
        1
    );
    assert_eq!(
        std::fs::read(&parent_rollout).unwrap(),
        parent_before,
        "compacting a fork must not touch its original's rollout"
    );

    let transcript = load_codex_transcript(
        &home,
        tmp.path(),
        &fork_locator.thread_id,
        Some(fork_locator.partition_date),
        fork.id,
    )
    .expect("the fork's transcript loads");
    let shapes: Vec<&str> = transcript
        .turns
        .iter()
        .map(|turn| match turn {
            Turn::User { .. } => "user",
            Turn::Agent { .. } => "agent",
            Turn::System { .. } => "marker",
            _ => "other",
        })
        .collect();
    assert_eq!(
        shapes,
        ["user", "agent", "marker"],
        "the original's exchange, then the fork's compaction; turns: {:#?}",
        transcript.turns
    );
    assert_eq!(empty_or_unfinished_agent_turns(&transcript), 0);

    let after = live_codex_turn(
        &adapter,
        &fork,
        tmp.path(),
        "What code word did I ask you to remember? Reply with only that word.",
    )
    .await;
    assert!(
        agent_reply(&after).to_uppercase().contains("EGRET-77"),
        "the compacted fork must keep the conversation it inherited; events: {after:?}"
    );
}

#[tokio::test]
#[ignore = "requires antigravity installed — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_model_change_is_reported_on_resume() {
    // The adapter passes the model with `--model` on each turn without
    // changing the harness's global settings.
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::new();
    let agent_id = Uuid::now_v7();
    // Turn 1 on model X.
    let mut agent = AgentRecord {
        model: Some("gemini-4-hydrogen".to_owned()),
        effort: Some("low".to_owned()),
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: agent_id,
        project_id: Uuid::now_v7(),
        name: "m4-agy".to_owned(),
        harness: HarnessKind::Antigravity,
        session_locator: None,
        created_at: chrono::Utc::now(),
    };

    let events1 = antigravity_live_turn(
        &adapter,
        &agent,
        cwd.path(),
        "Reply with only the word ack.",
        Uuid::now_v7(),
        // Turn 1 opens a fresh conversation and calls no tools.
        RetryPolicy::RetryOnKnownTransient,
    )
    .await;
    let (m1, _) = turn_end_model_effort(&events1).expect("turn 1 TurnEnd");
    assert_eq!(
        m1.as_deref(),
        Some("gemini-4-hydrogen"),
        "turn 1 per-turn model"
    );
    let conversation_id = antigravity_capture(&events1).expect("captured conversation id");

    // Turn 2: resume on model Y.
    agent.session_locator = Some(SessionLocator::Uuid(conversation_id));
    agent.model = Some("gemini-4-neon".to_owned());
    agent.effort = Some("low".to_owned());
    let events2 = antigravity_live_turn(
        &adapter,
        &agent,
        cwd.path(),
        "Reply with only the word ack.",
        Uuid::now_v7(),
        // Turn 2 resumes, and this test hydrates the transcript to assert
        // per-turn model order — a duplicated turn would corrupt exactly what
        // it measures. So this dispatch stays exposed to the upstream
        // transient by design; a red run here is re-run, not retried.
        RetryPolicy::Never,
    )
    .await;
    let (m2, _) = turn_end_model_effort(&events2).expect("turn 2 TurnEnd");
    assert_eq!(
        m2.as_deref(),
        Some("gemini-4-neon"),
        "turn 2 per-turn model"
    );

    // The reopened transcript reports the model each turn ran on.
    let hydrated =
        load_antigravity_transcript(&home_dir(), cwd.path(), Some(conversation_id), agent_id)
            .expect("hydrate");
    let models = hydrated_turn_models(&hydrated);
    assert_eq!(
        models.first().and_then(Option::as_deref),
        Some("gemini-4-hydrogen"),
        "hydrated turn 1; got {models:?}"
    );
    assert_eq!(
        models.last().and_then(Option::as_deref),
        Some("gemini-4-neon"),
        "hydrated last turn; got {models:?}"
    );
}

/// `agy -p` waits for a background command before it exits, then writes a
/// wake-up `SYSTEM_MESSAGE` and lets the model reply again in the same turn.
/// The prompt asks for `ack` at the start and `done` after the wake-up, each as
/// its own reply, so this fails if the follow-up is lost or arrives after
/// `TurnEnd`, if reopening shows the turn differently (a user message for the
/// wake-up, a split turn, a lost or doubled reply), or if `agy` stops waiting,
/// which `docs/limitations.md` and harness-behavior §6 describe. Pinned to Gemini 4 Hydrogen,
/// which starts the command in the background when asked.
#[tokio::test]
#[ignore = "requires antigravity installed — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_background_task_reopens_as_it_streamed() {
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::new();
    let agent = AgentRecord {
        model: Some("gemini-4-hydrogen".to_owned()),
        effort: Some("medium".to_owned()),
        ..live_antigravity_agent()
    };
    let prompt = "Start the shell command `sleep 10 && echo BG_DONE > bg_done.txt` as a \
                  background command, so you do not wait for it. As soon as it has started, \
                  reply with only the word ack. When the command finishes, reply with only \
                  the word done.";
    let events = antigravity_live_turn(
        &adapter,
        &agent,
        cwd.path(),
        prompt,
        Uuid::now_v7(),
        // The command writes into the workspace and the test hydrates the
        // transcript, so a retried turn would corrupt what it measures.
        RetryPolicy::Never,
    )
    .await;

    assert!(
        events.iter().any(|event| matches!(
            event,
            AdapterEvent::ToolCompleted { output, .. } if output.contains("running as a background task")
        )),
        "the model started no background task, so this run tested nothing; events: {events:?}"
    );
    let outcome = events.iter().find_map(|event| match event {
        AdapterEvent::TurnEnd { outcome, .. } => Some(outcome),
        _ => None,
    });
    assert!(
        matches!(outcome, Some(TurnOutcome::Completed)),
        "expected the turn to complete; events: {events:?}"
    );
    assert!(
        cwd.path().join("bg_done.txt").exists(),
        "agy -p ended the turn before its background command finished, so the description of \
         the wait in docs/limitations.md and harness-behavior §6 is stale; events: {events:?}"
    );

    let turn_end = events
        .iter()
        .position(|event| matches!(event, AdapterEvent::TurnEnd { .. }))
        .expect("a TurnEnd");
    assert!(
        !events[turn_end..]
            .iter()
            .any(|event| matches!(event, AdapterEvent::ContentChunk { .. })),
        "content arrived after TurnEnd, which the dispatcher drops; events: {events:?}"
    );
    // The adapter emits each reply record's text as one chunk, and reopening
    // keeps one text item per record, so separate items are separate replies.
    let live_items: Vec<&str> = events[..turn_end]
        .iter()
        .filter_map(|event| match event {
            AdapterEvent::ContentChunk {
                kind: ContentKind::Text,
                text,
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        ack_then_done_in_separate_replies(&live_items),
        "the live turn must say ack, then done in a later reply; got {live_items:?}"
    );
    let conversation_id = antigravity_capture(&events).expect("captured conversation id");
    let hydrated =
        load_antigravity_transcript(&home_dir(), cwd.path(), Some(conversation_id), agent.id)
            .expect("hydrate");
    let user_turns = hydrated
        .turns
        .iter()
        .filter(|turn| matches!(turn, Turn::User { .. }))
        .count();
    let agent_turns: Vec<&[TurnItem]> = hydrated
        .turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::Agent { items, .. } => Some(items.as_slice()),
            _ => None,
        })
        .collect();
    assert_eq!(
        (user_turns, agent_turns.len()),
        (1, 1),
        "reopening must show one message and one reply turn; turns: {:?}",
        hydrated.turns
    );
    let reopened_items: Vec<&str> = agent_turns[0]
        .iter()
        .filter_map(|item| match item {
            TurnItem::Text {
                kind: ContentKind::Text,
                text,
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        reopened_items, live_items,
        "reopening must show the replies the live view showed, with the same text, \
         count and order"
    );
}

/// How long the background-command live tests' command sleeps: well past
/// the wait they ask for, so `agy` moves the command to the background.
const BACKGROUNDED_COMMAND_SECONDS: u64 = 25;

/// The wait the background-command live tests ask the call for, within the
/// 10,000 ms cap in `agy`'s `run_command` schema, so the command is moved to
/// the background when that wait runs out.
const BACKGROUNDED_COMMAND_WAIT_MS: u64 = 5000;

/// A Stop must end a command `agy` has moved to the background (G52 in
/// `docs/harness-behavior.md`). The command's shell writes its pid and runs a
/// worker, a second shell that writes its own pid, sleeps, and then touches a
/// marker. The trailing `echo done` keeps `zsh` from running the worker in its
/// own place, so a kill that reaches only the shell fails this too. The Stop
/// comes once `agy` reports the command running as a background task. Before
/// the fix the shell outlived the Stop, reparented to launchd, and the marker
/// appeared.
#[tokio::test]
#[ignore = "requires antigravity installed — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_cancel_ends_a_command_moved_to_the_background() {
    let cwd = tempfile::TempDir::new().unwrap();
    let shell_file = cwd.path().join("shell.pid");
    let worker_file = cwd.path().join("worker.pid");
    let marker = cwd.path().join("marker");
    let prompt = format!(
        "Use the run_command tool to run exactly this command, with WaitMsBeforeAsync set to \
         {BACKGROUNDED_COMMAND_WAIT_MS}: echo $$ > {}; sh -c 'echo $$ > {}; sleep \
         {BACKGROUNDED_COMMAND_SECONDS}; touch {}'; echo done\nThen reply with the single word \
         ack.",
        shell_file.display(),
        worker_file.display(),
        marker.display()
    );
    let token = tokio_util::sync::CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let mut stream = AntigravityAdapter::new()
        .dispatch(
            &live_antigravity_agent(),
            cwd.path(),
            &prompt,
            Uuid::now_v7(),
            options,
        )
        .await
        .expect("dispatch should succeed with real agy");
    let (moved_tx, moved_rx) = tokio::sync::oneshot::channel();
    let command = shell_file.display().to_string();
    let collector = tokio::spawn(async move {
        let mut events = Vec::new();
        let mut moved_tx = Some(moved_tx);
        while let Some(event) = stream.next().await {
            if let AdapterEvent::ToolCompleted { output, .. } = &event
                && output.contains("running as a background task")
                && output.contains(&command)
                && let Some(moved) = moved_tx.take()
            {
                let _ = moved.send(());
            }
            events.push(event);
        }
        events
    });

    let moved = tokio::time::timeout(std::time::Duration::from_mins(2), moved_rx).await;
    if !matches!(moved, Ok(Ok(()))) {
        token.cancel();
        let events = collector.await.unwrap();
        panic!(
            "agy never reported the command running as a background task, so this run tested \
             nothing; events: {events:?}"
        );
    }
    let (Some(shell), Some(worker)) = (live_pid(&shell_file).await, live_pid(&worker_file).await)
    else {
        token.cancel();
        let events = collector.await.unwrap();
        panic!("the command never wrote both pids; events: {events:?}");
    };
    if shell == worker {
        token.cancel();
        let _ = collector.await;
        panic!("the worker ran in the shell's place, so this run tested nothing");
    }
    let found = std::time::Instant::now();
    let alive = |pid| nix::sys::signal::kill(pid, None).is_ok();
    let running_at_stop = alive(shell) && alive(worker);
    token.cancel();
    let events = tokio::time::timeout(std::time::Duration::from_secs(30), collector)
        .await
        .expect("the stopped turn ended within 30 s")
        .unwrap();
    let mut ended = (false, false);
    for _ in 0..300 {
        ended = (!alive(shell), !alive(worker));
        if ended == (true, true) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let finishes_at = found + std::time::Duration::from_secs(BACKGROUNDED_COMMAND_SECONDS + 3);
    tokio::time::sleep_until(finishes_at.into()).await;
    let finished = marker.exists();

    assert!(
        running_at_stop,
        "the command ended before the Stop, so this run tested nothing; events: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AdapterEvent::TurnEnd { .. })),
        "a stopped turn ends with no terminal; events: {events:?}"
    );
    assert_eq!(
        ended,
        (true, true),
        "(shell ended, worker ended) after the Stop (marker touched: {finished})"
    );
    assert!(
        !finished,
        "the command ran on after the Stop and touched its marker"
    );
}

/// A Stop during a foreground command must reopen with the call failed.
/// `agy` 1.5.22 and later save the stopped call's result with status
/// `CANCELED` and no `error`; older `agy` saved no result, and the call
/// reopened as failed only through the missing-result fallback, which the
/// output check rules out.
#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_stopped_command_reopens_as_failed() {
    let cwd = tempfile::TempDir::new().unwrap();
    let agent = live_antigravity_agent();
    let prompt = "Use the run_command tool to run exactly this command, with WaitMsBeforeAsync \
                  set to 10000: sleep 20\nThen reply with the single word ack.";
    let token = tokio_util::sync::CancellationToken::new();
    let options = DispatchOptions {
        cancel_token: token.clone(),
        ..Default::default()
    };
    let mut stream = AntigravityAdapter::new()
        .dispatch(&agent, cwd.path(), prompt, Uuid::now_v7(), options)
        .await
        .expect("dispatch should succeed with real agy");
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let collector = tokio::spawn(async move {
        let mut events = Vec::new();
        let mut started_tx = Some(started_tx);
        while let Some(event) = stream.next().await {
            if let AdapterEvent::ToolStarted { name, input, .. } = &event
                && name == "run_command"
                && input.to_string().contains("sleep 20")
                && let Some(started) = started_tx.take()
            {
                let _ = started.send(());
            }
            events.push(event);
        }
        events
    });

    let started = tokio::time::timeout(std::time::Duration::from_mins(2), started_rx).await;
    if !matches!(started, Ok(Ok(()))) {
        token.cancel();
        let events = collector.await.unwrap();
        panic!("the model never ran the command, so this run tested nothing; events: {events:?}");
    }
    // The command sleeps 20 s and `agy` waits 10 s before moving it to the
    // background, so at 3 s it still runs in the foreground.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    token.cancel();
    let events = tokio::time::timeout(std::time::Duration::from_secs(30), collector)
        .await
        .expect("the stopped turn ended within 30 s")
        .unwrap();

    let conversation_id = antigravity_capture(&events).expect("captured conversation id");
    let reopened =
        load_antigravity_transcript(&home_dir(), cwd.path(), Some(conversation_id), agent.id)
            .expect("reopen");
    let calls: Vec<(Option<&str>, Option<bool>)> = reopened
        .turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::Agent { items, .. } => Some(items),
            _ => None,
        })
        .flatten()
        .filter_map(|item| match item {
            TurnItem::Tool {
                name,
                output,
                is_error,
                ..
            } if name == "run_command" => Some((output.as_deref(), *is_error)),
            _ => None,
        })
        .collect();
    let [(Some(output), Some(true))] = calls.as_slice() else {
        panic!(
            "expected one run_command call reopened as failed; calls: {calls:?}; events: \
             {events:?}"
        );
    };
    assert_ne!(
        *output, MISSING_TOOL_RESULT_OUTPUT,
        "agy saved no result for the stopped call; events: {events:?}"
    );
}

/// The pid the live command wrote to `pid_file`, or `None` if it is not there
/// within two minutes. A pid of 0 or 1 counts as none: signalling either
/// would reach far beyond the command.
async fn live_pid(pid_file: &Path) -> Option<nix::unistd::Pid> {
    for _ in 0..1200 {
        if let Some(pid) = std::fs::read_to_string(pid_file)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
            .filter(|&pid| pid > 1)
        {
            return Some(nix::unistd::Pid::from_raw(pid));
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    None
}

/// Lowercased words with punctuation trimmed, so `Ack.` reads as `ack`.
fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|word| !word.is_empty())
        .collect()
}

/// A reply says `ack`, and a later reply says `done`.
fn ack_then_done_in_separate_replies(replies: &[&str]) -> bool {
    let says = |reply: &&str, word: &str| words(reply).iter().any(|w| w == word);
    replies
        .iter()
        .position(|reply| says(reply, "ack"))
        .is_some_and(|ack| replies[ack + 1..].iter().any(|reply| says(reply, "done")))
}

// ---------------------------------------------------------------------------
// Tool-facet drift guards (harness-behavior §3.6). These are the tests that
// notice when a CLI vendor changes its tool wire shapes: the fixture-driven
// facet tests prove the classifiers handle the *recorded* shapes; these prove
// those shapes still arrive from the current CLI. Cost note: the edit-driving
// tests deliberately sit above the one-word-reply discipline (~cents each) —
// the model must genuinely edit files for the facet to exist.
// ---------------------------------------------------------------------------

/// `(tool_use_id, name, facet)` for every live `ToolStarted`.
fn tool_started_facets(events: &[AdapterEvent]) -> Vec<(String, String, ToolFacet)> {
    events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ToolStarted {
                tool_use_id,
                name,
                facet,
                ..
            } => Some((tool_use_id.clone(), name.clone(), facet.clone())),
            _ => None,
        })
        .collect()
}

/// `(tool_use_id, facet)` for every hydrated tool item.
fn hydrated_tool_facets(t: &switchboard_harness::LoadedTranscript) -> Vec<(String, ToolFacet)> {
    t.turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::Agent { items, .. } => Some(items.iter().filter_map(|i| match i {
                TurnItem::Tool {
                    tool_use_id, facet, ..
                } => Some((tool_use_id.clone(), facet.clone())),
                _ => None,
            })),
            _ => None,
        })
        .flatten()
        .collect()
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_edit_emits_edit_facet() {
    // One turn exercises Read/Edit/Write/Bash so a single dispatch covers
    // four facet mappings; Grep is deliberately not requested (not every
    // environment exposes it in the default toolset).
    let cwd = tempfile::TempDir::new().unwrap();
    std::fs::write(cwd.path().join("alpha.txt"), "foo\n").unwrap();
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let Some(switchboard_core::SessionLocator::Uuid(session_id)) = agent.session_locator else {
        panic!("live_agent carries a Uuid locator");
    };

    let events: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "In the current directory, do these steps using exactly the named tool for each: \
             1) Use the Read tool to read alpha.txt. \
             2) Use the Edit tool to change foo to bar in alpha.txt. \
             3) Use the Write tool to create epsilon.txt containing exactly: hello world \
             4) Use the Bash tool to run: ls \
             Then reply with the single word done.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch")
        .collect()
        .await;

    let live = tool_started_facets(&events);
    let facet_of = |tool: &str| -> &ToolFacet {
        &live
            .iter()
            .find(|(_, n, _)| n == tool)
            .unwrap_or_else(|| {
                panic!(
                    "expected a {tool} call; got tools {:?}",
                    live.iter().map(|(_, n, _)| n).collect::<Vec<_>>()
                )
            })
            .2
    };
    let ToolFacet::Edit { files } = facet_of("Edit") else {
        panic!("Edit must classify as an Edit facet — Claude's Edit input shape drifted");
    };
    assert_eq!(files[0].edits[0].old, "foo");
    assert_eq!(files[0].edits[0].new, "bar");
    assert!(matches!(facet_of("Read"), ToolFacet::Read { .. }));
    assert!(matches!(facet_of("Write"), ToolFacet::Write { .. }));
    assert!(matches!(facet_of("Bash"), ToolFacet::Shell { .. }));

    // Two-call-site equivalence against the real session file: same
    // tool_use_id ⇒ same facet.
    let hydrated =
        load_claude_transcript(&home_dir(), cwd.path(), session_id, agent.id).expect("hydrate");
    let disk = hydrated_tool_facets(&hydrated);
    let mut compared = 0;
    for (id, name, live_facet) in &live {
        if let Some((_, disk_facet)) = disk.iter().find(|(did, _)| did == id) {
            assert_eq!(live_facet, disk_facet, "facet divergence for {name} ({id})");
            compared += 1;
        }
    }
    assert!(
        compared >= 4,
        "expected >=4 shared tool calls, compared {compared}"
    );
}

/// `ReportFindings` delivers a code review as tool input, and its tool result
/// carries none of the findings, so this facet is the only way Switchboard sees
/// the review. Guards the tool's name and input fields. In `-p` mode the tool
/// is sometimes deferred (observed @ 2.1.289), so the prompt allows a
/// `ToolSearch` load.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_report_findings_emits_findings_facet() {
    let cwd = tempfile::TempDir::new().unwrap();
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();
    let Some(switchboard_core::SessionLocator::Uuid(session_id)) = agent.session_locator else {
        panic!("live_agent carries a Uuid locator");
    };

    let events: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Call the ReportFindings tool exactly once. If it is not in your tool list yet, \
             load it with ToolSearch first. Use exactly one finding: file \"src/probe.py\", \
             line 7, summary \"Probe finding.\", failure_scenario \"Probe scenario.\", \
             verdict \"PLAUSIBLE\". Then reply with the single word ack.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch")
        .collect()
        .await;

    let live = tool_started_facets(&events);
    let calls: Vec<_> = live
        .iter()
        .filter(|(_, name, _)| name == "ReportFindings")
        .collect();
    assert_eq!(
        calls.len(),
        1,
        "expected exactly one ReportFindings call; got tools {:?}. Either the model ignored \
         \"exactly once\" or the CLI rejected a call and the model retried — the completion \
         check below tells the two apart",
        live.iter().map(|(_, n, _)| n).collect::<Vec<_>>()
    );
    let (id, _, facet) = calls[0];
    // The model copies the field names from the prompt, so a renamed or newly
    // required field shows up only as the CLI rejecting the call. The result
    // text itself is not asserted: Switchboard never reads it.
    let completed_ok = events.iter().find_map(|e| match e {
        AdapterEvent::ToolCompleted {
            tool_use_id,
            is_error,
            ..
        } if tool_use_id == id => Some(!is_error),
        _ => None,
    });
    assert_eq!(
        completed_ok,
        Some(true),
        "Claude Code did not accept the ReportFindings call (None = no result) — its input \
         schema may have changed"
    );
    let ToolFacet::Findings(report) = facet else {
        panic!("ReportFindings must classify as Findings — its input shape drifted: {facet:?}");
    };
    let (findings, text) = (&report.findings, &report.text);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].file, "src/probe.py");
    assert_eq!(findings[0].line, Some(7));
    assert_eq!(findings[0].summary, "Probe finding.");
    assert_eq!(findings[0].failure_scenario, "Probe scenario.");
    assert_eq!(
        findings[0].verdict,
        Some(switchboard_harness::FindingVerdict::Plausible)
    );
    assert!(text.contains("`src/probe.py:7`"), "{text}");

    let hydrated =
        load_claude_transcript(&home_dir(), cwd.path(), session_id, agent.id).expect("hydrate");
    let disk = hydrated_tool_facets(&hydrated);
    let (_, disk_facet) = disk
        .iter()
        .find(|(did, _)| did == id)
        .expect("the session file must hold the same ReportFindings call");
    assert_eq!(facet, disk_facet, "live and session-file facets diverged");
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_apply_patch_emits_edit_facet() {
    // The headline drift guard: Codex's edit split (live `file_change`
    // paths-only → turn-end `ToolFacetUpdated` with patch content → disk
    // `apply_patch` custom_tool_call) is the most shape-dependent path in
    // the facet design. Also covers the Shell facet in the same turn.
    let cwd = tempfile::TempDir::new().unwrap();
    std::fs::write(cwd.path().join("alpha.txt"), "foo\n").unwrap();
    let adapter = CodexAdapter::new();
    let mut agent = live_codex_agent();
    agent.model = Some("gpt-6.2-sol".to_owned());
    agent.effort = Some("medium".to_owned());

    let events: Vec<AdapterEvent> = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Use apply_patch to edit alpha.txt in the current directory, changing foo to bar. \
             Then run the shell command: ls. Then reply with the single word done.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch")
        .collect()
        .await;

    let live = tool_started_facets(&events);
    // Live edit announcement: paths + kind, no content.
    let (edit_id, _, live_edit) = live
        .iter()
        .find(|(_, n, _)| n == "file_change")
        .expect("Codex must announce the edit as a live file_change item — shape drifted");
    let ToolFacet::Edit { files: live_files } = live_edit else {
        panic!("file_change must classify as Edit");
    };
    assert!(
        live_files
            .iter()
            .any(|f| f.path.ends_with("alpha.txt") && matches!(f.change, EditChange::Modified)),
        "live edit facet must name alpha.txt as modified: {live_files:?}"
    );
    assert!(
        live.iter()
            .any(|(_, _, f)| matches!(f, ToolFacet::Shell { .. }))
    );

    // The turn-end upgrade: content-bearing facet for the same row, emitted
    // before TurnEnd (the dispatcher drops turn-scoped events post-terminal).
    let upgrade_idx = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::ToolFacetUpdated { tool_use_id, .. } if tool_use_id == edit_id))
        .expect("the live edit row must receive a ToolFacetUpdated from the enrichment read");
    let turn_end_idx = events
        .iter()
        .position(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .expect("TurnEnd");
    assert!(upgrade_idx < turn_end_idx, "upgrade must precede TurnEnd");
    let AdapterEvent::ToolFacetUpdated {
        facet: upgraded, ..
    } = &events[upgrade_idx]
    else {
        unreachable!();
    };
    let ToolFacet::Edit {
        files: upgraded_files,
    } = upgraded
    else {
        panic!("upgrade must carry an Edit facet");
    };
    assert!(
        upgraded_files.iter().any(|f| !f.edits.is_empty()),
        "the upgraded facet must carry before/after content"
    );

    // Disk side: the reload parser reconstructs the same content-bearing
    // facet from the apply_patch record.
    let (thread_id, date) = codex_capture(&events).expect("captured Codex locator");
    let hydrated = load_codex_transcript(&home_dir(), cwd.path(), &thread_id, Some(date), agent.id)
        .expect("hydrate");
    let disk_edit = hydrated_tool_facets(&hydrated)
        .into_iter()
        .find_map(|(_, f)| match f {
            ToolFacet::Edit { files } if files.iter().any(|x| !x.edits.is_empty()) => Some(files),
            _ => None,
        })
        .expect("reloaded transcript must carry a content-bearing Edit facet (apply_patch)");
    assert_eq!(
        &disk_edit, upgraded_files,
        "the upgraded live facet must equal the reload parser's facet"
    );
}

#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_run_command_emits_shell_facet() {
    let tmp = tempfile::TempDir::new().unwrap();
    let adapter = AntigravityAdapter::new();
    let agent = live_antigravity_agent();

    let events = antigravity_live_turn(
        &adapter,
        &agent,
        tmp.path(),
        // `echo` (not `ls`) — the model satisfies "list the directory" with its
        // dedicated `list_dir` tool, which never exercises the Shell mapping.
        "Run the shell command: echo switchboard-facet-probe. Then reply with the single word done.",
        Uuid::now_v7(),
        // Fresh conversation. This prompt does run a tool, but `echo` is
        // idempotent and the workspace is a discarded tempdir, so a second
        // attempt cannot leave different state behind.
        RetryPolicy::RetryOnKnownTransient,
    )
    .await;

    let live = tool_started_facets(&events);
    let shell = live
        .iter()
        .find_map(|(_, n, f)| match f {
            ToolFacet::Shell { command, .. } if n == "run_command" => Some(command.clone()),
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "run_command must classify as a Shell facet with a decoded CommandLine; observed tool calls: {:?}",
                live.iter().map(|(_, n, f)| (n.clone(), f.clone())).collect::<Vec<_>>()
            )
        });
    assert!(
        !shell.is_empty() && !shell.starts_with('\"'),
        "CommandLine must decode transcript.jsonl's string-encoding, got {shell:?}"
    );
}

/// agy 1.4.3 renamed the file tools a model calls (`read_file`, `edit_file`,
/// `write_file`, with new argument names) and no changelog entry said so;
/// their rows lost the file display and nothing failed. One turn drives all
/// three, and each must carry its facet live and again on reopen.
#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_file_tools_emit_read_edit_and_write_facets() {
    let tmp = tempfile::Builder::new()
        .prefix("agy-file-tools")
        .tempdir()
        .unwrap();
    std::fs::write(tmp.path().join("EDIT_ME.txt"), "alpha\n").unwrap();
    let adapter = AntigravityAdapter::new();
    let agent = live_antigravity_agent();

    let events = antigravity_live_turn(
        &adapter,
        &agent,
        tmp.path(),
        "Use your file tools, not shell commands or subagents: create a new file NEW.txt containing the word hello, then change alpha to omega in EDIT_ME.txt, then read EDIT_ME.txt. Then reply with only the word done.",
        Uuid::now_v7(),
        // Not idempotent: a second attempt would find omega where it expects
        // alpha, so the edit it measures would fail.
        RetryPolicy::Never,
    )
    .await;

    let live: Vec<ToolFacet> = tool_started_facets(&events)
        .into_iter()
        .map(|(_, _, facet)| facet)
        .collect();
    let calls = || {
        tool_started_facets(&events)
            .into_iter()
            .map(|(_, name, facet)| (name, facet))
            .collect::<Vec<_>>()
    };
    assert!(
        live.iter().any(|f| matches!(
            f,
            ToolFacet::Write { path, content, .. }
                if path.ends_with("NEW.txt") && content.contains("hello")
        )),
        "the file write must carry a Write facet; calls: {:?}",
        calls()
    );
    assert!(
        live.iter().any(|f| matches!(
            f,
            ToolFacet::Edit { files }
                if files.iter().any(|file| file.path.ends_with("EDIT_ME.txt")
                    && file.edits.iter().any(|e| e.old.contains("alpha") && e.new.contains("omega")))
        )),
        "the edit must carry an Edit facet with its before and after text; calls: {:?}",
        calls()
    );
    assert!(
        live.iter().any(|f| matches!(
            f,
            ToolFacet::Read { path } if path.ends_with("EDIT_ME.txt")
        )),
        "the read must carry a Read facet; calls: {:?}",
        calls()
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("EDIT_ME.txt")).unwrap(),
        "omega\n",
        "the edit must have happened through the tools"
    );

    let conversation_id = antigravity_capture(&events).expect("captured conversation id");
    let hydrated =
        load_antigravity_transcript(&home_dir(), tmp.path(), Some(conversation_id), agent.id)
            .expect("hydrate");
    let reopened: Vec<ToolFacet> = hydrated_tool_facets(&hydrated)
        .into_iter()
        .map(|(_, facet)| facet)
        .collect();
    assert_eq!(
        reopened, live,
        "reopening must show the same file displays as the live turn"
    );
}

#[tokio::test]
#[ignore = "requires agy authenticated (run `agy`) — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_multi_edit_draws_both_changes() {
    for attempt in 1..=2 {
        let tmp = tempfile::Builder::new()
            .prefix("agy-multi-edit")
            .tempdir()
            .unwrap();
        let cwd = tmp.path().canonicalize().unwrap();
        let path = cwd.join("EDIT_ME.txt");
        std::fs::write(&path, "alpha\nbravo\ncharlie\ndelta\n").unwrap();
        let adapter = AntigravityAdapter::new();
        let agent = AgentRecord {
            model: Some("gemini-4-neon".to_owned()),
            effort: Some("low".to_owned()),
            ..live_antigravity_agent()
        };
        let prompt = format!(
            "Use one edit_file call with Edits to replace alpha with ALPHA and delta with DELTA, in that order, in {}. Do not use the shell or subagents. Reply only ack.",
            path.display()
        );
        let events = antigravity_live_turn(
            &adapter,
            &agent,
            &cwd,
            &prompt,
            Uuid::now_v7(),
            RetryPolicy::Never,
        )
        .await;
        let edits: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                AdapterEvent::ToolStarted {
                    tool_use_id,
                    name,
                    input,
                    facet,
                    ..
                } if name == "edit_file" => Some((tool_use_id, input, facet)),
                _ => None,
            })
            .collect();
        let pairs: usize = edits
            .iter()
            .flat_map(|(_, _, facet)| match facet {
                ToolFacet::Edit { files } => files.as_slice(),
                _ => &[],
            })
            .map(|file| file.edits.len())
            .sum();
        let summary = format!(
            "attempt {attempt}: {} edit_file calls and {pairs} classified pairs",
            edits.len()
        );
        let completed = events.iter().any(|event| {
            matches!(event, AdapterEvent::TurnEnd { outcome, .. } if *outcome == TurnOutcome::Completed)
        });
        assert!(completed, "{summary}: the turn must complete");
        let applied = |id: &str| {
            events.iter().any(|event| matches!(
            event,
            AdapterEvent::ToolCompleted { tool_use_id, is_error: false, .. } if tool_use_id == id
        ))
        };
        let first = ("alpha", "ALPHA");
        let second = ("delta", "DELTA");
        let used_edits = edits.iter().any(|edit| edit.1.get("Edits").is_some());
        if used_edits {
            let [(id, _, facet)] = edits.as_slice() else {
                panic!("{summary}: expected exactly one edit_file call with Edits");
            };
            let expected = antigravity_expected_edit(&path, &[first, second]);
            assert_eq!(**facet, expected, "{summary}: live multi-edit facet");
            assert!(applied(id), "{summary}: multi-edit must succeed");
            assert_antigravity_multi_edit_reopens(&events, &cwd, agent.id, id, &expected, &summary);
        } else {
            let single_first = antigravity_expected_edit(&path, &[first]);
            let single_second = antigravity_expected_edit(&path, &[second]);
            assert!(
                matches!(edits.as_slice(), [(id_a, _, a), (id_b, _, b)]
                    if applied(id_a) && applied(id_b) &&
                        ((**a == single_first && **b == single_second) ||
                         (**b == single_first && **a == single_second))),
                "{summary}: without Edits, expected exactly two successful single edits"
            );
        }
        let disk_text = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("{summary}: could not read the edited file"));
        let expected_text = "ALPHA\nbravo\ncharlie\nDELTA\n";
        assert_eq!(disk_text, expected_text, "{summary}: edited file contents");
        if used_edits {
            eprintln!("live_antigravity_multi_edit: Edits passed on attempt {attempt}");
            return;
        }
        eprintln!("live_antigravity_multi_edit: {summary}, used two single edits");
    }
    panic!(
        "The model did not send `Edits` in either attempt, so this run did not exercise multi-edit."
    );
}

fn antigravity_expected_edit(path: &Path, pairs: &[(&str, &str)]) -> ToolFacet {
    ToolFacet::Edit {
        files: vec![EditedFile {
            path: path.display().to_string(),
            change: EditChange::Modified,
            edits: pairs
                .iter()
                .map(|(old, new)| EditPair {
                    old: (*old).to_owned(),
                    new: (*new).to_owned(),
                })
                .collect(),
            truncated: false,
            moved_to: None,
        }],
    }
}

fn assert_antigravity_multi_edit_reopens(
    events: &[AdapterEvent],
    cwd: &Path,
    agent_id: Uuid,
    tool_use_id: &str,
    expected: &ToolFacet,
    summary: &str,
) {
    let conversation_id = antigravity_capture(events)
        .unwrap_or_else(|| panic!("{summary}: no conversation ID was captured"));
    let hydrated = load_antigravity_transcript(&home_dir(), cwd, Some(conversation_id), agent_id)
        .unwrap_or_else(|_| panic!("{summary}: could not load the saved conversation"));
    let (facet, is_error, completed_at) = hydrated
        .turns
        .iter()
        .flat_map(|turn| match turn {
            Turn::Agent { items, .. } => items.as_slice(),
            _ => &[],
        })
        .find_map(|item| match item {
            TurnItem::Tool {
                tool_use_id: id,
                facet,
                is_error,
                completed_at,
                ..
            } if id == tool_use_id => Some((facet, is_error, completed_at)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{summary}: edit tool is missing from the reopened transcript"));
    assert_eq!(facet, expected, "{summary}: reopened multi-edit facet");
    assert_eq!(
        *is_error,
        Some(false),
        "{summary}: reopened edit must succeed"
    );
    assert!(
        completed_at.is_some(),
        "{summary}: reopened edit must have a completion timestamp"
    );
}

/// Run one minimal turn on `session_id`, asserting it completed.
async fn live_claude_seed_turn(adapter: &ClaudeCodeAdapter, agent: &AgentRecord, prompt: &str) {
    let events: Vec<AdapterEvent> = adapter
        .dispatch(
            agent,
            Path::new("/tmp"),
            prompt,
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("seed dispatch should launch")
        .collect()
        .await;
    assert!(
        events.iter().any(|e| matches!(
            e,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )),
        "seed turn should complete, got {events:?}"
    );
}

fn sole_live_terminal(events: &[AdapterEvent]) -> &AdapterEvent {
    let terminals: Vec<&AdapterEvent> = events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
        .collect();
    assert_eq!(
        terminals.len(),
        1,
        "exactly one terminal per turn, got {events:?}"
    );
    terminals[0]
}

/// A real `/compact` against the live CLI: the verified event protocol still
/// produces a completed turn whose occupancy comes from `compact_boundary`, and
/// the session file carries the boundary afterwards.
///
/// **The most expensive single live test in the suite.** A compaction is a
/// full-context summarization call — $0.10–0.20 on a one-to-two-turn session at
/// probe time (2026-09-16 @ 2.1.270), scaling with the conversation being
/// compacted. Keep it on a minimal session; never point it at a real one.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_compact_succeeds_and_reports_the_boundary() {
    let adapter = ClaudeCodeAdapter::new();
    let session_id = Uuid::now_v7();
    let agent = AgentRecord {
        name: "compact-success".to_owned(),
        session_locator: Some(SessionLocator::Uuid(session_id)),
        ..live_agent()
    };

    // Two seed turns, so the compaction has a small but real conversation to
    // summarize. (A one-turn session also compacts successfully — the refusal in
    // the companion test needs a session that has *already* been compacted.)
    live_claude_seed_turn(&adapter, &agent, "Reply with the single word 'ack'").await;
    live_claude_seed_turn(&adapter, &agent, "Reply with the single word 'ack' again").await;

    let events: Vec<AdapterEvent> = adapter
        .compact(
            &agent,
            Path::new("/tmp"),
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("compaction should launch on a materialized session")
        .collect()
        .await;

    let AdapterEvent::TurnEnd {
        outcome,
        usage,
        context_window_source,
        ..
    } = sole_live_terminal(&events)
    else {
        unreachable!("filtered to TurnEnd");
    };
    assert_eq!(
        *outcome,
        TurnOutcome::Completed,
        "compaction should complete, got {events:?}"
    );
    // The window is keyed by the boundary record's `uuid`, which the session
    // file must carry on the same record for the loader to reattach it.
    let Some(ContextWindowSource::StreamOnlyCompaction { boundary_id, .. }) = context_window_source
    else {
        panic!(
            "a compaction's window is keyed by its boundary record, got {context_window_source:?}"
        );
    };
    let usage = usage
        .as_ref()
        .expect("a successful compaction reports usage from compact_metadata");
    let (Some(before), Some(after)) = (usage.context_input_tokens, usage.context_tokens_after_turn)
    else {
        panic!("expected before/after occupancy, got {usage:?}");
    };
    assert!(
        after < before,
        "compaction should shrink the context: {before} → {after}"
    );
    assert!(
        usage.context_window.is_some_and(|w| u64::from(w) >= after),
        "the post-compaction `system/init` model should resolve an exact window, got {usage:?}"
    );

    // The durable half: the harness owns the boundary + recap, and that is what
    // survives a restart (the live row does not).
    // `claude_session_file_path` requires a CANONICAL cwd — on macOS `/tmp` is a
    // symlink to `/private/tmp`, and the un-canonicalized form encodes to a
    // directory that does not exist.
    let cwd = Path::new("/tmp").canonicalize().expect("canonicalize /tmp");
    let path = claude_session_file_path(&home_dir(), &cwd, &session_id);
    let contents = std::fs::read_to_string(&path).expect("session file should exist");
    assert!(
        contents.contains("\"compact_boundary\""),
        "session file at {} should record the compaction boundary",
        path.display()
    );
    // The saved boundary carries the same post-compaction size the stream
    // reported, and the reader puts it on the marker, so the bar reads the same
    // after a reopen as it did live.
    let loaded = load_claude_transcript(&home_dir(), Path::new("/tmp"), session_id, agent.id)
        .expect("the compacted session loads");
    let reopened = loaded.turns.iter().find_map(|turn| match turn {
        Turn::System {
            marker: switchboard_harness::SystemMarker::Compaction { context_after, .. },
            ..
        } => *context_after,
        _ => None,
    });
    assert_eq!(
        reopened,
        Some(switchboard_harness::CompactedContext {
            tokens: after,
            window: None,
        }),
        "turns: {:?}",
        loaded.turns
    );
    let saved_record = loaded.turns.iter().find_map(|turn| match turn {
        Turn::System {
            marker: switchboard_harness::SystemMarker::Compaction { record_id, .. },
            ..
        } => record_id.clone(),
        _ => None,
    });
    assert_eq!(
        saved_record.as_deref(),
        Some(boundary_id.as_str()),
        "the saved boundary record carries the id the stream reported"
    );
}

/// Compacting an **already-compacted** session: the CLI refuses with "Not enough
/// messages to compact", and that refusal must surface as a `Failed` turn
/// carrying the CLI's own message — **not** as the completed turn that `result`
/// alone would report (`subtype:"success"`, `is_error:false`, exit 0).
///
/// The precondition is load-bearing and was got wrong once: a *fresh* one-turn
/// session compacts **successfully**, so the refusal can only be reached by
/// compacting twice. That costs this test two compactions — but the second runs
/// against an already-summarized context, and the first is a one-turn session,
/// so both are at the cheap end. Same "keep it minimal" caveat as the test above.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_compact_refusal_surfaces_as_a_failed_turn() {
    let adapter = ClaudeCodeAdapter::new();
    let session_id = Uuid::now_v7();
    let agent = AgentRecord {
        name: "compact-refusal".to_owned(),
        session_locator: Some(SessionLocator::Uuid(session_id)),
        ..live_agent()
    };

    live_claude_seed_turn(&adapter, &agent, "Reply with the single word 'ack'").await;

    // First compaction: expected to succeed, and is only here to set up the
    // refusal. Asserted so a change in this precondition fails loudly here
    // rather than silently turning the real assertion below into a no-op.
    let first: Vec<AdapterEvent> = adapter
        .compact(
            &agent,
            Path::new("/tmp"),
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("first compaction should launch")
        .collect()
        .await;
    let AdapterEvent::TurnEnd {
        outcome: first_outcome,
        ..
    } = sole_live_terminal(&first)
    else {
        unreachable!("filtered to TurnEnd");
    };
    assert_eq!(
        *first_outcome,
        TurnOutcome::Completed,
        "a fresh one-turn session should compact successfully — if this now refuses,          the setup for the refusal below no longer holds"
    );

    // Second compaction, against the just-compacted context: too short.
    let events: Vec<AdapterEvent> = adapter
        .compact(
            &agent,
            Path::new("/tmp"),
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("second compaction should launch")
        .collect()
        .await;

    let AdapterEvent::TurnEnd {
        outcome,
        usage,
        stable_message_id,
        first_message_id,
        ..
    } = sole_live_terminal(&events)
    else {
        unreachable!("filtered to TurnEnd");
    };
    let TurnOutcome::Failed { kind, message } = outcome else {
        panic!(
            "a refused compaction must not report as completed — `result` says \
             success, the verdict says otherwise. Got {outcome:?}"
        );
    };
    assert_eq!(*kind, FailureKind::HarnessError);
    assert!(
        !message.trim().is_empty(),
        "the refusal should carry the CLI's own message"
    );
    assert_eq!(
        *usage, None,
        "a refused compaction must report no usage — a zero-valued record would \
         blank the context bar after a no-op"
    );
    assert_eq!(*stable_message_id, None);
    assert_eq!(*first_message_id, None);
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_compaction_limit_sets_the_window_claude_reports() {
    // The folder saves a size for the model, as a person's own `/autocompact`
    // does for every folder. A size has to win over it, and so does `auto`,
    // which Claude Code ignores in some of the places it accepts it.
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(tmp.path().join(".claude")).unwrap();
    std::fs::write(
        tmp.path().join(".claude/settings.local.json"),
        json!({"modelSettings": {"claude-haiku-5-5": {"autoCompactWindow": 1_000_000}}})
            .to_string(),
    )
    .unwrap();
    let adapter = ClaudeCodeAdapter::new();
    let mut agent = live_agent();
    // The full id, so the turn runs on the model the folder saves a size for
    // whatever the `haiku` alias points to.
    agent.model = Some("claude-haiku-5-5".to_owned());
    agent.compaction_limit = Some("500k".to_owned());

    let turn = adapter
        .dispatch(
            &agent,
            tmp.path(),
            "Reply with the single word ack",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let events: Vec<AdapterEvent> = turn.collect().await;
    let (outcome, _) = single_terminal(&events);
    assert!(matches!(outcome, TurnOutcome::Completed), "got {outcome:?}");

    let auto = model_list::claude_code()
        .unwrap()
        .auto_compaction_limit(Some("claude-haiku-5-5"))
        .map(u64::from);
    for (limit, window) in [("500k", Some(500_000)), ("auto", auto)] {
        agent.compaction_limit = Some(limit.to_owned());
        let events: Vec<AdapterEvent> = adapter
            .context_report(
                &agent,
                tmp.path(),
                Uuid::now_v7(),
                DispatchOptions::default(),
            )
            .await
            .expect("a report should launch against the session the turn created")
            .collect()
            .await;
        let reported = events.iter().find_map(|event| match event {
            AdapterEvent::ContextReport { report, .. } => Some(report.max_tokens),
            _ => None,
        });
        assert_eq!(reported, Some(window), "{limit}: {events:?}");
    }
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_context_report_parses() {
    // The breakdown panel reads `assistant.context_usage`, a structured object
    // that appears in no published Claude Code documentation — it was found by
    // re-probing 2.1.274 with Switchboard's exact argv. A fixture replays the
    // shape we recorded and would keep passing forever after the CLI renamed a
    // key or dropped the object.
    //
    // **The failure mode this guards is a quiet downgrade, not a crash.** With
    // the object gone the decoder falls back to scraping the printed markdown,
    // which still produces a panel — one whose every token count is the CLI's
    // rounded figure (`4k`, `~30`) rather than the exact one. So this asserts
    // the *structured* path ran, which is the only thing that distinguishes the
    // two.
    //
    // Costs one extra local command and no model call: `/context` is
    // intercepted by the CLI (`total_cost_usd: 0`, empty `modelUsage`).
    let adapter = ClaudeCodeAdapter::new();
    let agent = live_agent();

    // A report needs a session to measure, and fails closed without one.
    let warmup = adapter
        .dispatch(
            &agent,
            Path::new("/tmp"),
            "Reply with the single word 'ack'",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("dispatch should succeed with real claude");
    let _: Vec<AdapterEvent> = warmup.collect().await;

    let turn_id = Uuid::now_v7();
    let stream = adapter
        .context_report(
            &agent,
            Path::new("/tmp"),
            turn_id,
            DispatchOptions::default(),
        )
        .await
        .expect("a context report should launch against the session the warmup created");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let report = events
        .iter()
        .find_map(|e| match e {
            AdapterEvent::ContextReport { report, .. } => Some(report),
            _ => None,
        })
        .expect("a `/context` run must emit exactly one ContextReport: {events:?}");

    assert!(
        !report.unparsed,
        "neither decoder could read the report — the CLI's output shape has moved: {}",
        report.raw
    );
    assert!(
        report
            .categories
            .iter()
            .all(|category| !category.approximate)
            && report.skills.iter().all(|skill| !skill.approximate),
        "every count is exact only on the structured path; an approximate one means \
         `context_usage` is gone and the markdown scraper ran instead: {report:?}"
    );
    assert!(
        report.max_tokens.is_some_and(|max| max > 0),
        "`raw_max_tokens` must still arrive — without it the panel has no scale and \
         renders no meters at all: {report:?}"
    );
    assert!(
        report.total_tokens.is_some_and(|used| used > 0),
        "`total_tokens` must still arrive: {report:?}"
    );
    assert!(
        !report.categories.is_empty(),
        "`categories` is the breakdown itself; an empty list is an empty panel: {report:?}"
    );
    assert!(
        report
            .categories
            .iter()
            .all(|category| !category.name.is_empty()),
        "every category renders under its own name: {report:?}"
    );

    // The report is swallowed whole: nothing downstream should have to know
    // that its markdown is not an answer.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::ContentChunk { .. })),
        "the printed table must not reach the transcript as content: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Completed,
                ..
            }
        )),
        "the report turn must complete: {events:?}"
    );
}

/// The drift detector for `account/rateLimits/read`.
///
/// **This is the primary mitigation for reading an undocumented, explicitly
/// experimental protocol.** `codex app-server` is marked `[experimental]` in
/// the CLI's own help and is absent from the published Codex documentation, so
/// its method names and response shapes can move without a version bump.
/// Nothing in the fixture suite would notice; everything there replays a stream
/// we recorded ourselves.
///
/// It asserts **structure, never values**. Which quotas an account holds, how
/// spent they are and when they reset all depend on the developer's plan and
/// the hour of the day — pinning any of those would make this fail for reasons
/// that have nothing to do with drift. What must stay true is that the account
/// can be *asked*, that the answer is keyed by limit id, and that each bucket
/// carries the fields the meter is built on.
///
/// Costs no quota and makes no model call, and succeeds while the account is
/// rate-limited — so unlike its neighbours here it can be run freely, including
/// when the rest of the Codex live suite is blocked.
///
/// **It also pins the one transport behavior no replay fake can model.**
/// Closing stdin after writing the requests — the obvious move, since we send
/// nothing else — makes `codex app-server` shut down *before* answering:
/// measured on 0.154.0, three runs closing stdin produced no response and three
/// leaving it open answered every time; re-probed across the 0.155.1 bump at
/// 20 closed (none answered) and 25 open (all answered). `fake_codex` replays a
/// recording and
/// would answer either way, so a regression that closed stdin passes the whole
/// hermetic suite and fails only here. No separate test for it: it exercises
/// the identical production call, so a second one would isolate nothing.
#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_account_usage_read_returns_named_buckets() {
    let usage = switchboard_harness::read_account_usage(
        Path::new("codex"),
        switchboard_harness::ACCOUNT_USAGE_TIMEOUT,
    )
    .await
    .expect("codex should answer account/rateLimits/read");

    assert!(
        !usage.rate_limits_by_limit_id.is_empty(),
        "an authenticated account should report at least one metered limit; got {usage:?}"
    );

    for (limit_id, bucket) in &usage.rate_limits_by_limit_id {
        assert!(
            bucket.is_object(),
            "bucket {limit_id} should be an object: {bucket}"
        );
        // The field the reader filters on to tell an account-wide allowance
        // from a model-specific reserve. It is legitimately `null` on the
        // account-wide buckets — what matters is that the key still exists. A
        // bucket missing it is skipped and reported rather than assumed
        // account-wide, so a rename does not mislabel a reserve; it empties the
        // section instead, which is why the key's presence is asserted here.
        assert!(
            bucket.get("normalModelSlug").is_some(),
            "bucket {limit_id} should carry `normalModelSlug` (null is fine): {bucket}"
        );
        // **Not a dependency — a watched field.** Exhaustion is inferred from
        // `usedPercent` reaching 100; this reason code is deliberately unread
        // (four of its five values are team/business billing states). Asserted
        // anyway because it is the only structured "you are blocked" signal the
        // payload carries, so we want to know if it disappears before deciding
        // whether to read it.
        assert!(
            bucket.get("rateLimitReachedType").is_some(),
            "bucket {limit_id} should carry `rateLimitReachedType`: {bucket}"
        );
        let window = bucket
            .get("primary")
            .unwrap_or_else(|| panic!("bucket {limit_id} should carry a `primary` window"));
        // A windowless bucket is a shape we have seen (`limit_id: "premium"`
        // arrives with both windows null on a refused turn), so `null` here is
        // tolerated — the meter skips those. A missing *key* is not.
        if !window.is_null() {
            assert!(
                window
                    .get("usedPercent")
                    .and_then(serde_json::Value::as_i64)
                    .is_some(),
                "window on {limit_id} should carry a numeric `usedPercent`: {window}"
            );
            assert!(
                window.get("resetsAt").is_some(),
                "window on {limit_id} should carry `resetsAt`: {window}"
            );
            assert!(
                window.get("windowDurationMins").is_some(),
                "window on {limit_id} should carry `windowDurationMins`: {window}"
            );
        }
    }

    // Asserted rather than merely typed. `lift_usage` collapses "absent" and
    // "null" into `None`, which is right for carrying the value and useless for
    // drift detection: were the field renamed, every read would report
    // "unknown" forever and a type-shaped check would pass. Nothing renders
    // from it — it states whether the account may work, which is a different
    // question from how full a window is — so this is a watched field like the
    // reason code above: a failure means the field moved, or a real account
    // returns null, and either is worth knowing before anything depends on it.
    assert!(
        usage.ordinary_usage_allowed.is_some(),
        "the account-level usage gate should carry a value: {usage:?}"
    );
}
