//! The server end to end, in process: a real listener on an ephemeral port
//! over a mock-harness `AppState`, driven by `rmcp`'s own client, and by raw
//! HTTP where a test needs a request that client never sends (no progress
//! token, a browser's `Origin`, a wrong `Host`, a client on protocol
//! 2026-07-28 without a session).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rmcp::model::{CallToolRequestParams, ProgressNotificationParam, ProtocolVersion};
use rmcp::service::{NotificationContext, RoleClient, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, ClientLifecycleMode, ClientServiceExt as _, ServiceExt};
use serde_json::{Value, json};
use switchboard_core::{
    AgentId, AgentRecord, AgentSelection, HarnessKind, Project, ProjectId, SendId,
};
use switchboard_harness::HarnessAdapter as _;
use switchboard_harness::antigravity::account_usage::AntigravityAccountUsage;
use switchboard_harness::antigravity::model_catalog;
use switchboard_harness::model_list;
use switchboard_prompts::{InMemorySecretStore, SecretStore};
use tokio::sync::Notify;

use crate::ops::change::{SelectionChange, SelectionChanges};
use crate::ops::ledger::{SendStatus, whole_seconds};
use crate::ops::send::{Body, OnBusyPolicy, SendRequest};
use crate::ops::test_support::{Script, TestEnv, await_turn_running};
use crate::ops::wait::{FIRST_PROGRESS_AFTER, WaitBudget};
use crate::state::TestSeam;

use super::server::{self, Listener};
use super::tools::ToolName;
use super::{AgentAccess, token};

const TOKEN: &str = "test-token";

async fn serve(env: &TestEnv) -> (Listener, String) {
    let listener = server::start(0, TOKEN.to_owned(), env.handle(), env.home())
        .await
        .unwrap();
    let url = format!("http://127.0.0.1:{}/mcp", listener.port());
    (listener, url)
}

/// A client that records the progress notifications it receives.
#[derive(Clone, Default)]
struct Recorder {
    progress: Arc<Mutex<Vec<f64>>>,
}

impl ClientHandler for Recorder {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.progress.lock().unwrap().push(params.progress);
    }
}

async fn connect(url: &str, token: &str) -> RunningService<RoleClient, Recorder> {
    connect_as(Recorder::default(), url, token).await
}

/// A client on protocol 2026-07-28, which opens with `server/discover` and has
/// no session. `rmcp`'s client in this mode does not fall back to
/// `initialize`, so connecting at all shows the server served it without one.
async fn connect_sessionless(url: &str, token: &str) -> RunningService<RoleClient, Recorder> {
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url).auth_header(token),
    );
    Recorder::default()
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap()
}

/// How a test client connects: with a session, as Codex does, or without
/// one, as Claude Code does on protocol 2026-07-28.
#[derive(Clone, Copy, Debug)]
enum Lifecycle {
    Session,
    Sessionless,
}

async fn connect_with(
    lifecycle: Lifecycle,
    url: &str,
    token: &str,
) -> RunningService<RoleClient, Recorder> {
    match lifecycle {
        Lifecycle::Session => connect(url, token).await,
        Lifecycle::Sessionless => connect_sessionless(url, token).await,
    }
}

async fn connect_as(
    recorder: Recorder,
    url: &str,
    token: &str,
) -> RunningService<RoleClient, Recorder> {
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url).auth_header(token),
    );
    recorder.serve(transport).await.unwrap()
}

/// Call a tool and return whether it was an error, and its JSON body.
async fn call(
    client: &RunningService<RoleClient, Recorder>,
    tool: &str,
    args: Value,
) -> (bool, Value) {
    let Value::Object(args) = args else {
        panic!("arguments must be an object");
    };
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(args))
        .await
        .unwrap();
    let text = result.content[0].as_text().unwrap().text.clone();
    (
        result.is_error.unwrap_or(false),
        serde_json::from_str(&text).unwrap(),
    )
}

/// Call a tool that must succeed and return its `result`.
async fn ok(client: &RunningService<RoleClient, Recorder>, tool: &str, args: Value) -> Value {
    let (is_error, body) = call(client, tool, args).await;
    assert!(!is_error, "{tool} failed: {body}");
    body["result"].clone()
}

fn uuid(value: &Value) -> uuid::Uuid {
    value.as_str().unwrap().parse().unwrap()
}

/// A project on disk that this state has not opened, with one agent.
fn unopened_project(env: TestEnv) -> (TestEnv, ProjectId, AgentId) {
    let mut env = env;
    let project_id = env.project("p");
    let agent_id = env.agent(project_id, "worker");
    (env.restart(), project_id, agent_id)
}

/// Send to the agent in process and return the send id.
async fn send_in_process(env: &TestEnv, project_id: ProjectId, agent_id: AgentId) -> SendId {
    crate::ops::send::send(
        env.handle(),
        env.home(),
        SendRequest {
            project_id,
            recipients: vec![agent_id],
            body: Body::Text {
                text: "work".to_owned(),
            },
            on_busy: OnBusyPolicy::Refuse,
            idempotency_key: None,
            attachments: Vec::new(),
        },
        WaitBudget::default_wait(),
    )
    .await
    .unwrap()
    .send_id
}

#[tokio::test]
async fn a_pending_account_read_does_not_hold_other_mcp_tools_or_finished_waits() {
    let mut env = TestEnv::new();
    let project_id = env.project("p");
    let agent_id = env.agent(project_id, "worker");
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    env.state.antigravity_usage_reader.set_read(Arc::new({
        let (entered, release, reads) = (entered.clone(), release.clone(), reads.clone());
        move |_| {
            reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (entered, release) = (entered.clone(), release.clone());
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                Some(AntigravityAccountUsage {
                    groups: vec![json!({ "buckets": [{
                        "id": "gemini-5h", "window": "5h", "remaining_fraction": 0.75,
                    }] })],
                })
            })
        }
    }));
    let (listener, url) = serve(&env).await;
    let client = connect(&url, TOKEN).await;
    let check_while_pending = async {
        entered.notified().await;
        let projects = ok(&client, "list_projects", json!({})).await;
        assert_eq!(uuid(&projects[0]["id"]), project_id);
        let waited = ok(
            &client,
            "wait_agent",
            json!({ "project_id": project_id, "agent_id": agent_id, "timeout_seconds": 0 }),
        )
        .await;
        assert_eq!(waited["status"], "idle");
        assert_eq!(waited["usage"], json!([]));
        release.notify_one();
    };
    let (reading, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(ok(&client, "get_usage", json!({})), check_while_pending)
    })
    .await
    .expect("unrelated tools and finished waits must not wait on the account reader");
    assert_eq!(reading[0]["windows"][0]["scope"], "model_pool");
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    client.cancel().await.unwrap();
    listener.stop().await;
}

#[tokio::test]
async fn a_client_lists_projects_creates_an_agent_sends_and_waits() {
    lists_projects_creates_an_agent_sends_and_waits(Lifecycle::Session).await;
}

#[tokio::test]
async fn a_client_without_a_session_lists_projects_creates_an_agent_sends_and_waits() {
    lists_projects_creates_an_agent_sends_and_waits(Lifecycle::Sessionless).await;
}

async fn lists_projects_creates_an_agent_sends_and_waits(lifecycle: Lifecycle) {
    let mut env = TestEnv::new();
    let project_id = env.project("p");
    let env = env.restart();
    let (listener, url) = serve(&env).await;
    let client = connect_with(lifecycle, &url, TOKEN).await;

    let projects = ok(&client, "list_projects", json!({})).await;
    assert_eq!(uuid(&projects[0]["id"]), project_id);
    assert_eq!(projects[0]["status"], "idle");
    crate::commands::set_project_archived_impl(&env.state, project_id, true)
        .await
        .unwrap();
    let projects = ok(&client, "list_projects", json!({})).await;
    assert_eq!(
        projects,
        json!([]),
        "an archived project is left out by default"
    );
    let projects = ok(
        &client,
        "list_projects",
        json!({ "include_archived": true }),
    )
    .await;
    assert_eq!(uuid(&projects[0]["id"]), project_id);
    assert_eq!(projects[0]["archived"], true);
    crate::commands::set_project_archived_impl(&env.state, project_id, false)
        .await
        .unwrap();

    let agent = ok(
        &client,
        "create_agent",
        json!({ "project_id": project_id, "name": "coder", "harness": "claude_code" }),
    )
    .await;
    let agent_id = uuid(&agent["id"]);

    let receipt = ok(
        &client,
        "send",
        json!({ "project_id": project_id, "recipients": [agent_id], "text": "hello" }),
    )
    .await;
    let send_id = uuid(&receipt["send_id"]);
    assert_eq!(receipt["recipients"][0]["status"], "accepted");

    let mut reply = Value::Null;
    for _ in 0..20 {
        reply = ok(
            &client,
            "wait_send",
            json!({ "project_id": project_id, "send_id": send_id, "timeout_seconds": 5 }),
        )
        .await;
        if reply["done"] == true {
            break;
        }
    }
    assert_eq!(reply["done"], true, "{reply}");
    assert_eq!(reply["recipients"][0]["status"], "completed");
    assert_eq!(reply["recipients"][0]["text"], "ack: hello");

    client.cancel().await.unwrap();
    listener.stop().await;
}

/// A timestamp field of a tool result.
fn instant(value: &Value) -> DateTime<Utc> {
    value
        .as_str()
        .and_then(|text| text.parse().ok())
        .unwrap_or_else(|| panic!("not a timestamp: {value}"))
}

/// The turn times reach the client as fields of each recipient, with `now`
/// once at the top of the result: a completed recipient's start, end, and
/// spans, a running one's start and span, and in `wait_any_send` one `now`
/// over every send.
#[tokio::test]
async fn wait_results_carry_each_recipients_turn_times_and_one_now() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let (listener, url) = serve(&env).await;
    let client = connect(&url, TOKEN).await;

    let completed = send_in_process(&env, project_id, agent_id).await;
    let done = ok(
        &client,
        "wait_send",
        json!({ "project_id": project_id, "send_id": completed, "timeout_seconds": 30 }),
    )
    .await;
    assert_eq!(done["recipients"][0]["status"], "completed", "{done}");
    let recipient = &done["recipients"][0];
    let now = instant(&done["now"]);
    let started = instant(&recipient["started_at"]);
    let ended = instant(&recipient["ended_at"]);
    assert!(started <= ended && ended <= now, "{done}");
    assert_eq!(
        recipient["duration_seconds"],
        whole_seconds(started, ended),
        "{done}"
    );
    assert_eq!(
        recipient["seconds_since_ended"],
        whole_seconds(ended, now),
        "{done}"
    );
    assert!(recipient.get("running_seconds").is_none(), "{done}");

    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("working", &gate));
    let running = send_in_process(&env, project_id, agent_id).await;
    await_turn_running(&env.state, agent_id).await;
    let mut reply = Value::Null;
    for _ in 0..50 {
        reply = ok(
            &client,
            "wait_send",
            json!({ "project_id": project_id, "send_id": running, "timeout_seconds": 1 }),
        )
        .await;
        if reply["recipients"][0]["status"] == "running" {
            break;
        }
    }
    assert_eq!(reply["recipients"][0]["status"], "running", "{reply}");
    let recipient = &reply["recipients"][0];
    let started = instant(&recipient["started_at"]);
    assert_eq!(
        recipient["running_seconds"],
        whole_seconds(started, instant(&reply["now"])),
        "{reply}"
    );
    for absent in ["ended_at", "duration_seconds", "seconds_since_ended"] {
        assert!(recipient.get(absent).is_none(), "{absent}: {reply}");
    }

    let any = ok(
        &client,
        "wait_any_send",
        json!({ "project_id": project_id, "send_ids": [completed, running], "timeout_seconds": 1 }),
    )
    .await;
    instant(&any["now"]);
    assert!(
        any["sends"]
            .as_array()
            .unwrap()
            .iter()
            .all(|send| send.get("now").is_none()),
        "the sends share the one now at the top: {any}"
    );

    gate.notify_waiters();
    client.cancel().await.unwrap();
    listener.stop().await;
}

#[tokio::test]
async fn the_tool_list_is_the_catalog_and_declares_the_result_size() {
    tool_list_is_the_catalog_and_declares_the_result_size(Lifecycle::Session).await;
}

#[tokio::test]
async fn without_a_session_the_tool_list_is_the_catalog_and_declares_the_result_size() {
    tool_list_is_the_catalog_and_declares_the_result_size(Lifecycle::Sessionless).await;
}

/// The instructions come from `initialize` with a session and from
/// `server/discover` without one.
async fn tool_list_is_the_catalog_and_declares_the_result_size(lifecycle: Lifecycle) {
    let env = TestEnv::new();
    let (listener, url) = serve(&env).await;
    let client = connect_with(lifecycle, &url, TOKEN).await;

    let info = client.peer_info().unwrap();
    assert!(
        info.instructions
            .as_deref()
            .is_some_and(|i| i.contains("wait_send")),
        "the instructions describe the loop"
    );
    // Claude Code cuts server instructions at 4,096 characters and shows the
    // model only the text before the cut (its MCP documentation, "Tool search
    // for MCP server authors", rechecked 2026-10-18; recorded in
    // docs/research/mcp-client-behavior.md).
    assert!(
        info.instructions
            .as_deref()
            .is_some_and(|i| i.chars().count() < 4_096),
        "the instructions fit under Claude Code's cut"
    );
    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    let expected: Vec<&str> = ToolName::ALL.iter().map(|t| t.as_str()).collect();
    assert_eq!(names, expected);
    let instructions = info.instructions.as_deref().unwrap();
    for name in &expected {
        assert!(
            instructions.contains(name),
            "the instructions name every tool, so a client that loads tools on demand can find {name}"
        );
    }
    let forward = tools.iter().find(|t| t.name == "forward").unwrap();
    let source = &forward.input_schema["properties"]["sources"]["items"];
    assert!(
        source["properties"]["agent_id"].is_object()
            && source["properties"]["project_id"].is_object(),
        "a forward source's shape is spelled out in place, not behind a definition a client may drop: {source}"
    );
    assert_eq!(
        source["required"],
        json!(["agent_id"]),
        "a source in the call's own project needs no project_id"
    );
    assert!(
        source["properties"]["send_id"].is_object(),
        "a forward source can name one of its agent's replies: {source}"
    );
    let run = tools.iter().find(|t| t.name == "run_workflow").unwrap();
    let input_source =
        &run.input_schema["properties"]["forward_sources"]["additionalProperties"]["items"];
    assert!(
        input_source["properties"]["agent_id"].is_object()
            && input_source["properties"].get("send_id").is_none(),
        "a workflow input is filled from latest answers only: {input_source}"
    );
    let selection = tools
        .iter()
        .find(|t| t.name == "set_agent_model_and_effort")
        .unwrap();
    assert_eq!(
        selection.input_schema["required"],
        json!(["project_id", "agent_id"]),
        "model, effort and compaction limit can be left out"
    );
    for axis in ["model", "effort", "compaction_limit"] {
        let property = &selection.input_schema["properties"][axis];
        assert!(
            property.is_object() && property.get("default").is_none(),
            "leaving {axis} out keeps it and null resets it, so the schema declares no default: {property}"
        );
    }
    for tool in &tools {
        let meta = tool.meta.as_ref().unwrap();
        assert_eq!(
            meta.0.get("anthropic/maxResultSizeChars"),
            Some(&json!(100_000)),
            "{}",
            tool.name
        );
        assert!(tool.description.as_ref().is_some_and(|d| !d.is_empty()));
        // Claude Code cuts a tool's description at 4,096 characters when the
        // tool loads up front (tool search off), the same source as above.
        assert!(
            tool.description
                .as_deref()
                .is_some_and(|d| d.chars().count() < 4_096),
            "{}'s description fits under Claude Code's cut",
            tool.name
        );
    }
    let wait = tools.iter().find(|t| t.name == "wait_send").unwrap();
    let description = wait.description.as_deref().unwrap();
    assert!(description.contains("Claude Code") && description.contains("Codex"));
    for name in ["create_agent", "set_agent_model_and_effort"] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        assert_selection_tool_documentation(tool);
        assert_compaction_limit_documentation(tool);
    }

    client.cancel().await.unwrap();
    listener.stop().await;
}

fn assert_compaction_limit_documentation(metadata: &rmcp::model::Tool) {
    let tool: &str = metadata.name.as_ref();
    let description = metadata.description.as_deref().unwrap();
    let limit = metadata.input_schema["properties"]["compaction_limit"]["description"]
        .as_str()
        .unwrap();
    assert!(
        limit.contains("near which the harness replaces older messages with a summary"),
        "{tool}: {limit}"
    );
    for (harness, values) in [
        ("claude_code", "auto, 300k, 400k, 500k, 1m."),
        ("codex", "auto, 475k, 828k."),
        ("antigravity", "no compaction limit."),
    ] {
        assert!(
            description.contains(&format!("- {harness}: {values}")),
            "{tool} should list {harness}'s limits"
        );
    }
    // An omitted limit takes the value in Settings on a create and is kept on a
    // change, so neither line may call its value a default.
    for (prefix, harness) in [
        ("- claude_code: auto", HarnessKind::ClaudeCode),
        ("- codex: auto", HarnessKind::Codex),
    ] {
        let line = line_after(description, prefix, tool);
        let value = harness.default_compaction_limit().unwrap();
        assert!(
            line.contains(&format!("Settings hold {value} unless changed."))
                && !line.contains("default"),
            "{tool}: {line}"
        );
        assert_auto_sizes(line, model_list::for_harness(harness).unwrap(), tool);
    }
}

/// Reads the sizes out of a harness's line, such as "200k on a, b, which take
/// only auto, and 400k on every other known model.", and checks what it says of
/// each model in the table.
fn assert_auto_sizes(line: &str, list: &model_list::ModelList, tool: &str) {
    const REST: &str = "every other known model";
    let (_, sizes) = line.split_once(": ").unwrap();
    let end = sizes.find(REST).unwrap() + REST.len();
    let after = &sizes[end..];
    let groups: Vec<(u32, Vec<&str>, bool)> = sizes[..end]
        .split(", and ")
        .map(|group| {
            let (size, models) = group.split_once(" on ").unwrap();
            let thousands: u32 = size.strip_suffix('k').expect(line).parse().unwrap();
            let named = models.trim_end_matches(", which take only auto");
            (
                thousands * 1000,
                named.split(", ").collect(),
                named != models,
            )
        })
        .collect();
    assert!(after.starts_with('.'), "{tool}: {line}");
    for model in list.callable_models() {
        let id = model.value.as_str();
        let (size, _, only_auto) = groups
            .iter()
            .find(|(_, models, _)| models.contains(&id))
            .or(groups.last())
            .unwrap();
        let tokens = list.auto_compaction_limit(Some(id)).unwrap();
        assert!(
            size.abs_diff(tokens) <= 500,
            "{tool} gives {id} {size}, and the table {tokens}: {line}"
        );
        assert_eq!(
            *only_auto,
            list.fitting_compaction_limits(Some(id)).next().is_none(),
            "{tool} on whether {id} takes only auto: {line}"
        );
    }
}

#[test]
fn one_auto_size_for_every_model_is_said_of_all_of_them() {
    let list: model_list::ModelList = serde_json::from_value(json!({
        "models": [
            { "value": "a", "label": "A", "context_window": 1_000_000, "auto_compaction_limit": 400_000 },
            { "value": "b", "label": "B", "context_window": 1_000_000, "auto_compaction_limit": 400_000 },
        ],
        "efforts": [],
        "compaction_limits": [{ "value": "500k", "label": "500K", "tokens": 500_000 }],
        "left_out": [],
    }))
    .unwrap();
    assert_eq!(
        super::tools::auto_sizes_text(&list),
        "400k on all known models"
    );
}

fn assert_selection_tool_documentation(metadata: &rmcp::model::Tool) {
    let tool: &str = metadata.name.as_ref();
    let description = metadata.description.as_deref().unwrap();
    let effort = metadata.input_schema["properties"]["effort"]["description"]
        .as_str()
        .unwrap();
    assert!(
        effort.contains("Switchboard allows for the selected model"),
        "{tool}: {effort}"
    );
    let effort_default = if tool == "create_agent" {
        "Omit or pass null to inherit"
    } else {
        "Omit to keep it"
    };
    assert!(effort.contains(effort_default), "{tool}: {effort}");

    let claude = model_list::claude_code().unwrap();
    let codex = model_list::codex().unwrap();
    let antigravity = model_catalog::catalog().unwrap();
    for (harness, ids, levels, exceptions) in [
        (
            "claude_code",
            claude
                .models
                .iter()
                .map(|model| model.value.as_str())
                .collect::<Vec<_>>(),
            "low, medium, high, xhigh, max",
            &[
                ("Not xhigh on ", "claude-sonnet-4-6"),
                ("Not xhigh on ", "claude-opus-4-6"),
                ("No effort level on ", "claude-haiku-4-5-20251001"),
            ][..],
        ),
        (
            "codex",
            codex
                .models
                .iter()
                .map(|model| model.value.as_str())
                .collect(),
            "low, medium, high, xhigh, max, ultra, persistent",
            &[
                ("Not ultra or persistent on ", "gpt-6-luna"),
                ("Not persistent on ", "gpt-6.2-sol"),
            ][..],
        ),
        (
            "antigravity",
            antigravity
                .models
                .iter()
                .map(|model| model.value.as_str())
                .collect(),
            "low, medium, high, xhigh",
            &[
                ("Not xhigh on ", "gemini-4-carbon"),
                ("Not xhigh on ", "claude-opus-5-5"),
                ("No effort level on ", "gemini-pro-orchestrator"),
            ][..],
        ),
    ] {
        let line = line_after(description, &format!("- {harness}: models "), tool);
        let body = line
            .strip_prefix(&format!("{}. Efforts {levels}.", ids.join(", ")))
            .unwrap_or_else(|| {
                panic!(
                    "{tool}: {harness} should list the offered models and provider levels: {line}"
                )
            });
        for (what, id) in exceptions {
            let ids = body
                .split(". ")
                .find_map(|sentence| sentence.trim().strip_prefix(what))
                .unwrap_or_else(|| panic!("{tool}: {harness} has no {what:?} sentence: {body}"));
            assert!(
                ids.trim_end_matches('.')
                    .split(", ")
                    .any(|listed| listed == *id),
                "{tool}: {harness} should list {id} after {what:?}: {ids}"
            );
        }
    }
    assert_eq!(
        description.contains("Switchboard restricts persistent on gpt-6.3-astra over MCP."),
        crate::ops::change::mcp_effort_is_restricted(HarnessKind::Codex, "persistent"),
    );
}

/// The rest of the description line that starts with `prefix`.
fn line_after<'a>(description: &'a str, prefix: &str, tool: &str) -> &'a str {
    description
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("{tool} has no line starting {prefix:?}:\n{description}"))
}

#[tokio::test]
async fn a_tool_error_is_a_result_with_a_code_and_a_message() {
    let (env, project_id, _agent_id) = unopened_project(TestEnv::new());
    let (listener, url) = serve(&env).await;
    let client = connect(&url, TOKEN).await;

    let stranger = uuid::Uuid::now_v7();
    let (is_error, body) = call(
        &client,
        "send",
        json!({ "project_id": project_id, "recipients": [stranger], "text": "hi" }),
    )
    .await;
    assert!(is_error);
    assert_eq!(body["code"], "unknown_recipient");
    assert!(body["message"].as_str().is_some_and(|m| !m.is_empty()));

    // A malformed or misspelt argument is the caller's error too, as a
    // result rather than a protocol error.
    let (is_error, body) = call(
        &client,
        "send",
        json!({ "project_id": project_id, "recipients": [], "text": "hi", "on_bsy": "queue" }),
    )
    .await;
    assert!(is_error);
    assert_eq!(body["code"], "invalid_argument");
    let (is_error, body) = call(&client, "list_agents", json!({ "project_id": "nope" })).await;
    assert!(is_error);
    assert_eq!(body["code"], "invalid_argument");

    client.cancel().await.unwrap();
    listener.stop().await;
}

#[tokio::test]
async fn work_start_tools_report_project_not_found_for_an_unknown_project() {
    let (env, _, agent_id) = unopened_project(TestEnv::new());
    let project_id = uuid::Uuid::now_v7();
    let (listener, url) = serve(&env).await;
    let client = connect(&url, TOKEN).await;
    for (tool, args) in [
        (
            "send",
            json!({ "project_id": project_id, "recipients": [agent_id], "text": "hello" }),
        ),
        (
            "forward",
            json!({ "project_id": project_id, "recipients": [agent_id], "sources": [{ "agent_id": agent_id }] }),
        ),
        (
            "create_agent",
            json!({ "project_id": project_id, "name": "other", "harness": "claude_code" }),
        ),
        (
            "fork_agent",
            json!({ "project_id": project_id, "agent_id": agent_id, "text": "branch" }),
        ),
        (
            "compact_agent",
            json!({ "project_id": project_id, "agent_id": agent_id }),
        ),
        (
            "run_workflow",
            json!({ "project_id": project_id, "name": "test" }),
        ),
    ] {
        let (is_error, body) = call(&client, tool, args).await;
        assert!(is_error, "{tool}: {body}");
        assert_eq!(body["code"], "project_not_found", "{tool}: {body}");
    }
    client.cancel().await.unwrap();
    listener.stop().await;
}

#[tokio::test]
async fn a_client_is_refused_archiving_a_busy_project_and_archives_and_unarchives_an_idle_one() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("working", &gate));
    let (listener, url) = serve(&env).await;
    let client = connect(&url, TOKEN).await;

    let receipt = ok(
        &client,
        "send",
        json!({ "project_id": project_id, "recipients": [agent_id], "text": "work", "idempotency_key": "prior-work" }),
    )
    .await;
    await_turn_running(&env.state, agent_id).await;
    let (is_error, body) = call(
        &client,
        "archive_project",
        json!({ "project_id": project_id }),
    )
    .await;
    assert!(is_error, "a busy project is not archived: {body}");
    assert_eq!(body["code"], "agent_busy");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("wait_agent")
                && m.contains("wait_workflow")
                && m.contains("ask the user")),
        "{body}"
    );
    let projects = ok(&client, "list_projects", json!({})).await;
    assert_eq!(uuid(&projects[0]["id"]), project_id, "still listed");
    assert_eq!(projects[0]["archived"], false);

    gate.notify_one();
    let mut reply = Value::Null;
    for _ in 0..20 {
        reply = ok(
            &client,
            "wait_send",
            json!({ "project_id": project_id, "send_id": receipt["send_id"], "timeout_seconds": 5 }),
        )
        .await;
        if reply["done"] == true {
            break;
        }
    }
    assert_eq!(reply["done"], true, "{reply}");
    let waited = ok(
        &client,
        "wait_agent",
        json!({ "project_id": project_id, "agent_id": agent_id, "timeout_seconds": 10 }),
    )
    .await;
    assert_eq!(waited["status"], "idle", "{waited}");

    let archived = ok(
        &client,
        "archive_project",
        json!({ "project_id": project_id }),
    )
    .await;
    assert_eq!(archived["archived"], true);
    assert_eq!(archived["changed"], true);
    assert_eq!(uuid(&archived["id"]), project_id);
    assert_eq!(ok(&client, "list_projects", json!({})).await, json!([]));
    let all = ok(
        &client,
        "list_projects",
        json!({ "include_archived": true }),
    )
    .await;
    assert_eq!(all[0]["archived"], true);
    assert!(all[0].get("archive_revision").is_none());
    let request =
        assert_archived_requests_refused(&env, &client, project_id, agent_id, &receipt["send_id"])
            .await;

    let restored = ok(
        &client,
        "unarchive_project",
        json!({ "project_id": project_id }),
    )
    .await;
    assert_eq!(restored["archived"], false);
    assert_eq!(restored["changed"], true);
    let retry = ok(&client, "send", request).await;
    let reply = ok(
        &client,
        "wait_send",
        json!({ "project_id": project_id, "send_id": retry["send_id"], "timeout_seconds": 5 }),
    )
    .await;
    assert_eq!(
        reply["recipients"][0]["text"], "ack: after restore",
        "{reply}"
    );
    let projects = ok(&client, "list_projects", json!({})).await;
    assert_eq!(
        uuid(&projects[0]["id"]),
        project_id,
        "back in the default list"
    );

    client.cancel().await.unwrap();
    listener.stop().await;
}

async fn assert_archived_requests_refused(
    env: &TestEnv,
    client: &RunningService<RoleClient, Recorder>,
    project_id: ProjectId,
    agent_id: AgentId,
    prior_send: &Value,
) -> Value {
    let list = ok(client, "list_agents", json!({ "project_id": project_id })).await;
    assert_eq!(list[0]["id"], agent_id.to_string());
    let conversation = ok(
        client,
        "read_conversation",
        json!({ "project_id": project_id }),
    )
    .await;
    assert!(conversation.to_string().contains("work"));
    let previous_receipt = ok(client, "send", json!({
        "project_id": project_id, "recipients": [agent_id], "text": "work", "idempotency_key": "prior-work"
    })).await;
    assert_eq!(&previous_receipt["send_id"], prior_send);
    let request = json!({ "project_id": project_id, "recipients": [agent_id], "text": "after restore", "idempotency_key": "restore-retry" });
    let journal = std::fs::read(env.journal_path(project_id)).unwrap();
    let project_root = env.state.store.project_root(project_id);
    let entries = |name: &str| {
        std::fs::read_dir(project_root.join(name))
            .ok()
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let runs = entries("runs");
    let attachments = entries("attachments");
    let attachment = env.store_root.path().join("attachment.txt");
    std::fs::write(&attachment, "archive fixture").unwrap();
    for (tool, args) in [
        ("send", request.clone()),
        (
            "send",
            json!({ "project_id": project_id, "recipients": [agent_id], "text": "attached", "attachments": [attachment] }),
        ),
        (
            "forward",
            json!({ "project_id": project_id, "recipients": [agent_id], "sources": [{ "agent_id": agent_id }] }),
        ),
        (
            "create_agent",
            json!({ "project_id": project_id, "name": "other", "harness": "claude_code" }),
        ),
        (
            "fork_agent",
            json!({ "project_id": project_id, "agent_id": agent_id, "text": "branch" }),
        ),
        (
            "compact_agent",
            json!({ "project_id": project_id, "agent_id": agent_id }),
        ),
        (
            "run_workflow",
            json!({ "project_id": project_id, "name": "test", "is_builtin": false }),
        ),
    ] {
        let (is_error, body) = call(client, tool, args).await;
        assert!(is_error, "{tool}: {body}");
        assert_eq!(body["code"], "project_archived", "{tool}: {body}");
        let guide = body["message"].as_str().unwrap();
        assert!(
            guide.contains("unarchive_project") && guide.contains(&project_id.to_string()),
            "{body}"
        );
    }
    assert_eq!(
        std::fs::read(env.journal_path(project_id)).unwrap(),
        journal
    );
    assert_eq!(entries("runs"), runs);
    assert_eq!(entries("attachments"), attachments);
    let list = ok(client, "list_agents", json!({ "project_id": project_id })).await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    request
}

/// A raw POST of `body` to the server, as a browser or a misconfigured
/// client would send it.
async fn post(
    url: &str,
    headers: &[(reqwest::header::HeaderName, String)],
    body: &Value,
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::ACCEPT,
            "application/json, text/event-stream",
        )
        .body(body.to_string());
    for (name, value) in headers {
        request = request.header(name.clone(), value.clone());
    }
    request.send().await.unwrap()
}

fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "raw", "version": "0" }
        }
    })
}

fn bearer(token: &str) -> (reqwest::header::HeaderName, String) {
    (reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
}

#[tokio::test]
async fn requests_without_the_token_or_from_a_web_page_are_refused() {
    use reqwest::header::{HOST, ORIGIN};
    let env = TestEnv::new();
    let (listener, url) = serve(&env).await;
    let port = listener.port();

    let status = |headers: Vec<(reqwest::header::HeaderName, String)>| {
        let url = url.clone();
        async move { post(&url, &headers, &initialize()).await.status().as_u16() }
    };
    assert_eq!(status(vec![]).await, 401, "no token");
    assert_eq!(status(vec![bearer("wrong")]).await, 401, "wrong token");
    assert_eq!(
        status(vec![
            bearer(TOKEN),
            (ORIGIN, "https://evil.example".to_owned())
        ])
        .await,
        403,
        "a web page's origin"
    );
    assert_eq!(
        status(vec![bearer(TOKEN), (ORIGIN, "null".to_owned())]).await,
        403,
        "a sandboxed page's origin"
    );
    assert_eq!(
        status(vec![bearer(TOKEN), (HOST, format!("evil.example:{port}"))]).await,
        403,
        "a rebound host name"
    );
    let other_port = if port == 65_535 { port - 1 } else { port + 1 };
    assert_eq!(
        status(vec![
            bearer(TOKEN),
            (HOST, format!("localhost:{other_port}"))
        ])
        .await,
        403,
        "localhost on another port"
    );
    assert_eq!(status(vec![bearer(TOKEN)]).await, 200, "a client");
    assert_eq!(
        status(vec![bearer(TOKEN), (HOST, format!("localhost:{port}"))]).await,
        200,
        "a client naming localhost"
    );
    assert_eq!(
        status(vec![
            bearer(TOKEN),
            (ORIGIN, format!("http://localhost:{port}"))
        ])
        .await,
        200,
        "this server's own origin"
    );

    listener.stop().await;
}

#[tokio::test]
async fn stopping_ends_open_streams_and_waits_the_turn_keeps_running_and_the_port_rebinds() {
    stopping_with_a_wait_open(Lifecycle::Session).await;
}

#[tokio::test]
async fn stopping_with_a_sessionless_wait_open_returns_promptly_and_the_port_rebinds() {
    stopping_with_a_wait_open(Lifecycle::Sessionless).await;
}

/// The stop answers the wait, closes the client's connection without
/// waiting out [`server::STOP_GRACE`], leaves the turn running, and frees the
/// port.
async fn stopping_with_a_wait_open(lifecycle: Lifecycle) {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("partial", &gate));
    let (listener, url) = serve(&env).await;
    let port = listener.port();
    let client = Arc::new(connect_with(lifecycle, &url, TOKEN).await);

    let receipt = ok(
        &client,
        "send",
        json!({ "project_id": project_id, "recipients": [agent_id], "text": "work" }),
    )
    .await;
    let send_id = uuid(&receipt["send_id"]);
    await_turn_running(&env.state, agent_id).await;

    // A wait in flight, holding its stream open.
    let waiting = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            let Value::Object(args) = json!({
                "project_id": project_id, "send_id": send_id, "timeout_seconds": 600
            }) else {
                unreachable!()
            };
            client
                .call_tool(CallToolRequestParams::new("wait_send").with_arguments(args))
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());

    let stopping = std::time::Instant::now();
    let stopped = tokio::time::timeout(Duration::from_secs(5), listener.stop()).await;
    assert!(stopped.is_ok(), "stopping returned promptly");
    assert!(
        stopping.elapsed() < server::STOP_GRACE,
        "the connection closed without waiting out the grace: {:?}",
        stopping.elapsed()
    );
    // The client's wait ends with an answer, not a dropped stream.
    let answered = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .expect("the client's wait ended")
        .unwrap()
        .expect("the wait answered before its session ended");
    let text = answered.content[0].as_text().unwrap().text.clone();
    let reply: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(reply["result"]["done"], false, "{reply}");

    // The agent's turn is untouched by the server stopping.
    assert_eq!(
        env.state.ledger.send(send_id).unwrap().recipients[0].status,
        SendStatus::Running
    );
    gate.notify_one();
    let reply = crate::ops::send::wait_send(
        &env.state,
        project_id,
        send_id,
        &WaitBudget::new(Some(5), false),
        &env.home(),
    )
    .await
    .unwrap();
    assert_eq!(reply.recipients[0].status, SendStatus::Completed);

    let again = server::start(port, TOKEN.to_owned(), env.handle(), env.home()).await;
    assert!(again.is_ok(), "the same port binds again at once");
    again.unwrap().stop().await;
}

/// The `_meta` a client on protocol 2026-07-28 sends with every request, as
/// Claude Code 2.1.337 sends it, with a progress token when given one.
fn modern_meta(progress_token: Option<&str>) -> Value {
    let mut meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "modern", "version": "0" },
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    if let Some(token) = progress_token {
        meta["progressToken"] = json!(token);
    }
    meta
}

/// A POST of `body` from a client on protocol 2026-07-28: no session id, and
/// the headers Claude Code 2.1.337 sends. The response comes back unread, so a
/// caller can stream it or drop it.
async fn post_2026_07_28(router: &axum::Router, body: &Value) -> axum::response::Response {
    use tower::ServiceExt as _;
    let method = body["method"].as_str().unwrap().to_owned();
    let mut request = axum::http::Request::post("/mcp")
        .header(axum::http::header::HOST, "127.0.0.1:1")
        .header(axum::http::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header(
            axum::http::header::ACCEPT,
            "application/json, text/event-stream",
        )
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", method);
    if let Some(name) = body["params"]["name"].as_str() {
        request = request.header("mcp-name", name);
    }
    router
        .clone()
        .oneshot(
            request
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// A response read to its end: its status, the session id it gave if any,
/// and its JSON-RPC answer, whether that came as plain JSON or as an event.
async fn answered(response: axum::response::Response) -> (u16, Option<String>, Value) {
    let status = response.status().as_u16();
    let session = response
        .headers()
        .get("mcp-session-id")
        .map(|value| value.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let message = serde_json::from_str(text)
        .or_else(|_| {
            let data = text
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .find(|data| data.contains("\"result\"") || data.contains("\"error\""))
                .unwrap_or("null");
            serde_json::from_str(data.trim())
        })
        .unwrap_or(Value::Null);
    (status, session, message)
}

#[tokio::test]
async fn a_client_on_2026_07_28_is_served_without_a_session() {
    let env = TestEnv::new();
    let (router, _shutdown) = in_process(&env);

    let discover = json!({
        "jsonrpc": "2.0", "id": 1, "method": "server/discover",
        "params": { "_meta": modern_meta(None) }
    });
    let (status, session, message) = answered(post_2026_07_28(&router, &discover).await).await;
    assert_eq!(status, 200, "server/discover answered: {message}");
    assert_eq!(session, None);
    assert!(
        message["result"]["supportedVersions"]
            .as_array()
            .is_some_and(|versions| versions.contains(&json!("2026-07-28"))),
        "{message}"
    );

    let call = tool_call(2, "list_projects", &json!({}), Some(modern_meta(None)));
    let (status, session, message) = answered(post_2026_07_28(&router, &call).await).await;
    assert_eq!(status, 200, "tools/call answered: {message}");
    assert_eq!(session, None);
    assert_eq!(message["result"]["isError"], false, "{message}");

    // The same endpoint still gives a session to a client that opens with
    // `initialize`.
    open_session(&router).await;
}

// --- timing, in process ------------------------------------------------------------
//
// The timing tests run the clock paused and drive the router in process: a
// paused clock jumps to the next timer whenever nothing is ready, and a real
// socket's readiness can arrive a moment late, long enough for the clock to
// jump past a session's timers. In process, nothing waits on the OS.
//
// They also turn off the pings on open event streams. `rmcp` schedules each
// ping from the system clock rather than the runtime's, so under a paused
// clock every ping is already due and the stream pings in a tight loop, which
// keeps the clock from ever jumping. The pings do not decide when a session
// ends, so the session lifetime these tests see is the production one.

/// The server's router for a made-up port, and its shutdown.
fn in_process(env: &TestEnv) -> (axum::Router, server::Shutdown) {
    let shutdown = server::Shutdown::new();
    let router = server::router(
        1,
        TOKEN.to_owned(),
        env.handle(),
        env.home(),
        &shutdown,
        None,
    );
    (router, shutdown)
}

async fn post_in_process(
    router: &axum::Router,
    session: Option<&str>,
    body: &Value,
) -> axum::response::Response {
    use tower::ServiceExt as _;
    let mut request = axum::http::Request::post("/mcp")
        .header(axum::http::header::HOST, "127.0.0.1:1")
        .header(axum::http::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header(
            axum::http::header::ACCEPT,
            "application/json, text/event-stream",
        );
    if let Some(session) = session {
        request = request.header("mcp-session-id", session);
    }
    router
        .clone()
        .oneshot(
            request
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// Open a session: `initialize`, then `notifications/initialized`.
async fn open_session(router: &axum::Router) -> String {
    let response = post_in_process(router, None, &initialize()).await;
    assert_eq!(response.status().as_u16(), 200);
    let session = response.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_owned();
    read_sse(response, 1).await;
    let initialized = post_in_process(
        router,
        Some(&session),
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;
    assert_eq!(initialized.status().as_u16(), 202);
    session
}

/// Read an SSE response until the message answering request `id` arrives;
/// return it and every progress notification seen before it. The stream can
/// stay open after the answer, so reading stops there, not at its end.
async fn read_sse(response: axum::response::Response, id: u64) -> (Value, Vec<f64>) {
    use futures::StreamExt as _;
    let mut stream = response.into_body().into_data_stream();
    let mut pending = String::new();
    let mut progress = Vec::new();
    loop {
        let chunk = stream
            .next()
            .await
            .unwrap_or_else(|| panic!("the stream ended before answering {id}"))
            .unwrap();
        pending.push_str(std::str::from_utf8(&chunk).unwrap());
        while let Some(end) = pending.find('\n') {
            let line: String = pending.drain(..=end).collect();
            let Some(data) = line.trim_end().strip_prefix("data:") else {
                continue;
            };
            let Ok(message) = serde_json::from_str::<Value>(data.trim()) else {
                continue;
            };
            if message["method"] == "notifications/progress" {
                progress.push(message["params"]["progress"].as_f64().unwrap());
            } else if message["id"] == id {
                return (message, progress);
            }
        }
    }
}

fn wait_send_call(project_id: ProjectId, send_id: SendId, meta: Option<Value>) -> Value {
    let mut params = json!({
        "name": "wait_send",
        "arguments": { "project_id": project_id, "send_id": send_id, "timeout_seconds": 900 }
    });
    if let Some(meta) = meta {
        params["_meta"] = meta;
    }
    json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": params })
}

fn tool_reply(message: &Value) -> Value {
    let text = message["result"]["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_wait_without_a_progress_token_returns_by_fifty_seconds_whatever_it_asked_for() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("partial", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;

    let started = tokio::time::Instant::now();
    let response = post_in_process(
        &router,
        Some(&session),
        &wait_send_call(project_id, send_id, None),
    )
    .await;
    let (message, progress) = read_sse(response, 2).await;
    let elapsed = started.elapsed();

    assert_eq!(tool_reply(&message)["result"]["done"], false);
    assert_eq!(
        tool_reply(&message)["result"]["capped_to_seconds"],
        50,
        "the reply says the wait was shortened"
    );
    assert!(progress.is_empty(), "nothing to keep alive");
    assert!(
        elapsed >= Duration::from_secs(50) && elapsed <= Duration::from_secs(55),
        "returned after {elapsed:?}"
    );
    gate.notify_one();
}

/// Wait until the server is running exactly `count` tool calls. Fails after a
/// minute of paused time, well short of the 900-second wait the tests ask for.
async fn until_calls_in_flight(shutdown: &server::Shutdown, count: usize) {
    tokio::time::timeout(Duration::from_mins(1), async {
        while shutdown.calls_in_flight() != count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("calls in flight stayed at {}", shutdown.calls_in_flight()));
}

#[tokio::test(start_paused = true)]
async fn a_client_cancel_ends_a_running_wait() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("never reached", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, shutdown) = in_process(&env);
    let session = open_session(&router).await;

    let _stream = post_in_process(
        &router,
        Some(&session),
        &wait_send_call(
            project_id,
            send_id,
            Some(json!({ "progressToken": "wait-1" })),
        ),
    )
    .await;
    until_calls_in_flight(&shutdown, 1).await;

    let cancel = post_in_process(
        &router,
        Some(&session),
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 2, "reason": "the user pressed escape" }
        }),
    )
    .await;
    assert_eq!(cancel.status().as_u16(), 202);
    until_calls_in_flight(&shutdown, 0).await;
    gate.notify_one();
}

#[tokio::test(start_paused = true)]
async fn a_kept_alive_wait_runs_past_five_minutes_with_progress_every_minute() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("done at last", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;

    let release = Arc::clone(&gate);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(450)).await;
        release.notify_one();
    });
    let started = tokio::time::Instant::now();
    let response = post_in_process(
        &router,
        Some(&session),
        &wait_send_call(
            project_id,
            send_id,
            Some(json!({ "progressToken": "wait-1" })),
        ),
    )
    .await;
    let (message, progress) = read_sse(response, 2).await;
    let elapsed = started.elapsed();

    let reply = tool_reply(&message);
    assert_eq!(reply["result"]["done"], true, "{reply}");
    assert!(
        reply["result"]["capped_to_seconds"].is_null(),
        "a kept-alive wait ran as asked: {reply}"
    );
    assert_eq!(reply["result"]["recipients"][0]["status"], "completed");
    assert_eq!(reply["result"]["recipients"][0]["text"], "done at last");
    assert!(
        elapsed > Duration::from_mins(5),
        "ran past Claude Code's 300-second silence limit: {elapsed:?}"
    );
    assert_eq!(
        progress,
        vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0],
        "one notification five seconds in and one per minute after, in a 450-second wait"
    );

    // The session is still usable afterwards.
    let listed = post_in_process(
        &router,
        Some(&session),
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
    )
    .await;
    assert_eq!(listed.status().as_u16(), 200);
    let (message, _) = read_sse(listed, 3).await;
    assert!(
        message["result"]["tools"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
    );
}

// --- clients without a session (2026-07-28), in process ---------------------------

/// Claude Code 2.1.337 drops a 2026-07-28 request whose HTTP status has not
/// arrived after 60 seconds, and `rmcp` sends that status only with the call's
/// first message.
#[tokio::test(start_paused = true)]
async fn a_sessionless_kept_alive_wait_sends_its_status_within_seconds() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("never reached", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, _shutdown) = in_process(&env);

    let started = tokio::time::Instant::now();
    let response = post_2026_07_28(
        &router,
        &wait_send_call(project_id, send_id, Some(modern_meta(Some("wait-1")))),
    )
    .await;
    let status_after = started.elapsed();

    assert_eq!(response.status().as_u16(), 200);
    assert!(response.headers().get("mcp-session-id").is_none());
    assert!(
        status_after < Duration::from_mins(1),
        "Claude Code drops a request whose status has not arrived after 60 seconds: {status_after:?}"
    );
    assert!(
        status_after <= FIRST_PROGRESS_AFTER + Duration::from_secs(1),
        "the status arrived after {status_after:?}"
    );
    gate.notify_one();
}

#[tokio::test(start_paused = true)]
async fn a_sessionless_kept_alive_wait_runs_past_five_minutes_with_progress_every_minute() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("done at last", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, _shutdown) = in_process(&env);

    let release = Arc::clone(&gate);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(450)).await;
        release.notify_one();
    });
    let started = tokio::time::Instant::now();
    let response = post_2026_07_28(
        &router,
        &wait_send_call(project_id, send_id, Some(modern_meta(Some("wait-1")))),
    )
    .await;
    let (message, progress) = read_sse(response, 2).await;
    let elapsed = started.elapsed();

    let reply = tool_reply(&message);
    assert_eq!(reply["result"]["done"], true, "{reply}");
    assert!(
        reply["result"]["capped_to_seconds"].is_null(),
        "a kept-alive wait ran as asked: {reply}"
    );
    assert!(
        elapsed > Duration::from_mins(5),
        "ran past Claude Code's 300-second silence limit: {elapsed:?}"
    );
    assert_eq!(
        progress,
        vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0],
        "one notification five seconds in and one per minute after, in a 450-second wait"
    );
}

/// The server sends a progress notification due as a wait ends before the
/// wait's result: one after it would reach a client that has finished the call.
#[tokio::test(start_paused = true)]
async fn a_sessionless_wait_sends_its_last_progress_before_its_result() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("partial", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, _shutdown) = in_process(&env);

    let request = tool_call(
        2,
        "wait_send",
        &json!({ "project_id": project_id, "send_id": send_id, "timeout_seconds": 65 }),
        Some(modern_meta(Some("wait-2"))),
    );
    let response = post_2026_07_28(&router, &request).await;
    let body = tokio::time::timeout(
        Duration::from_mins(5),
        axum::body::to_bytes(response.into_body(), usize::MAX),
    )
    .await
    .expect("the stream ended after the result")
    .unwrap();
    let messages: Vec<Value> = std::str::from_utf8(&body)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str(data.trim()).ok())
        .collect();
    let progress: Vec<f64> = messages
        .iter()
        .filter(|m| m["method"] == "notifications/progress")
        .map(|m| m["params"]["progress"].as_f64().unwrap())
        .collect();
    assert_eq!(
        progress,
        vec![1.0, 2.0],
        "one five seconds in and one as the 65-second wait ends"
    );
    let last = messages.last().unwrap();
    assert_eq!(last["id"], 2, "the result comes last: {messages:?}");
    assert_eq!(tool_reply(last)["result"]["done"], false, "{last}");
    gate.notify_one();
}

/// A project whose agent's actor is held starting a turn for `held_for` from
/// now, or for the rest of the test, so a listing's busy check on it waits
/// that long.
async fn a_project_with_an_agent_starting_a_turn(
    held_for: Option<Duration>,
) -> (TestEnv, ProjectId, Arc<Notify>) {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter
        .push(Script::reply("ack").holding_dispatch(&gate));
    send_in_process(&env, project_id, agent_id).await;
    // Long enough for the actor to reach the held dispatch.
    tokio::time::sleep(Duration::from_secs(1)).await;
    if let Some(held_for) = held_for {
        let release = Arc::clone(&gate);
        tokio::spawn(async move {
            tokio::time::sleep(held_for).await;
            release.notify_one();
        });
    }
    (env, project_id, gate)
}

fn listing_args(tool: &str, project_id: ProjectId) -> Value {
    if tool == "list_agents" {
        json!({ "project_id": project_id })
    } else {
        json!({})
    }
}

/// A listing's busy check waits on an agent whose actor is still starting a
/// turn. The listing sends its status within seconds, as a wait does, so a
/// client without a session keeps the call past 60 seconds.
async fn a_listing_held_by_a_starting_agent_keeps_a_sessionless_client(tool: &str) {
    let (env, project_id, _gate) =
        a_project_with_an_agent_starting_a_turn(Some(Duration::from_secs(70))).await;
    let (router, _shutdown) = in_process(&env);

    let started = tokio::time::Instant::now();
    let response = post_2026_07_28(
        &router,
        &tool_call(
            2,
            tool,
            &listing_args(tool, project_id),
            Some(modern_meta(Some("list-2"))),
        ),
    )
    .await;
    let status_after = started.elapsed();
    let (message, progress) = read_sse(response, 2).await;
    let elapsed = started.elapsed();

    assert!(
        status_after < Duration::from_mins(1),
        "Claude Code drops a request whose status has not arrived after 60 seconds: {status_after:?}"
    );
    assert!(
        elapsed >= Duration::from_secs(70),
        "the listing waited for the agent: {elapsed:?}"
    );
    assert_eq!(progress, vec![1.0, 2.0]);
    assert_eq!(message["result"]["isError"], false, "{message}");
}

#[tokio::test(start_paused = true)]
async fn list_projects_held_by_a_starting_agent_keeps_a_sessionless_client() {
    a_listing_held_by_a_starting_agent_keeps_a_sessionless_client("list_projects").await;
}

#[tokio::test(start_paused = true)]
async fn list_agents_held_by_a_starting_agent_keeps_a_sessionless_client() {
    a_listing_held_by_a_starting_agent_keeps_a_sessionless_client("list_agents").await;
}

/// Without a progress token a listing runs to its end: Claude Desktop's Chat
/// mode, through `mcp-remote` on a session, sends no token and still accepts
/// a result after 72 seconds.
async fn a_listing_without_a_progress_token_outlasts_fifty_seconds(
    tool: &str,
    lifecycle: Lifecycle,
) {
    let (env, project_id, _gate) =
        a_project_with_an_agent_starting_a_turn(Some(Duration::from_secs(55))).await;
    let (router, _shutdown) = in_process(&env);
    let args = listing_args(tool, project_id);
    let session = match lifecycle {
        Lifecycle::Session => Some(open_session(&router).await),
        Lifecycle::Sessionless => None,
    };

    let started = tokio::time::Instant::now();
    let (is_error, body) = match &session {
        Some(session) => call_in_process(&router, session, 2, tool, &args).await,
        None => call_sessionless(&router, 2, tool, &args, None).await,
    };
    let elapsed = started.elapsed();

    assert!(!is_error, "{body}");
    assert!(body["result"].is_array(), "{body}");
    assert!(
        elapsed >= Duration::from_secs(55),
        "the listing waited for the agent: {elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn list_projects_without_a_progress_token_outlasts_fifty_seconds() {
    a_listing_without_a_progress_token_outlasts_fifty_seconds(
        "list_projects",
        Lifecycle::Sessionless,
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn list_agents_without_a_progress_token_outlasts_fifty_seconds() {
    a_listing_without_a_progress_token_outlasts_fifty_seconds(
        "list_agents",
        Lifecycle::Sessionless,
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn list_projects_on_a_session_without_a_progress_token_outlasts_fifty_seconds() {
    a_listing_without_a_progress_token_outlasts_fifty_seconds("list_projects", Lifecycle::Session)
        .await;
}

#[tokio::test(start_paused = true)]
async fn list_agents_on_a_session_without_a_progress_token_outlasts_fifty_seconds() {
    a_listing_without_a_progress_token_outlasts_fifty_seconds("list_agents", Lifecycle::Session)
        .await;
}

/// With a progress token a listing is kept alive for an hour, as a wait is,
/// and then says it changed nothing, so the caller knows calling again is
/// safe.
#[tokio::test(start_paused = true)]
async fn a_listing_kept_alive_ends_at_an_hour_having_changed_nothing() {
    let (env, project_id, _gate) = a_project_with_an_agent_starting_a_turn(None).await;
    let (router, _shutdown) = in_process(&env);

    let started = tokio::time::Instant::now();
    let response = post_2026_07_28(
        &router,
        &tool_call(
            2,
            "list_agents",
            &listing_args("list_agents", project_id),
            Some(modern_meta(Some("list-hour"))),
        ),
    )
    .await;
    let (message, progress) = read_sse(response, 2).await;
    let elapsed = started.elapsed();

    assert!(
        elapsed >= Duration::from_hours(1) && elapsed < Duration::from_secs(3601),
        "{elapsed:?}"
    );
    assert_eq!(progress.len(), 60, "one five seconds in, then one a minute");
    assert_eq!(message["result"]["isError"], true, "{message}");
    let body = tool_reply(&message);
    assert_eq!(body["code"], "internal");
    assert_eq!(
        body["message"],
        "list_agents did not finish within 3600 seconds, waiting for an agent that is starting a turn to say whether it is busy; the listing changed nothing, so call it again"
    );
}

/// A client without a session cancels a call by closing its response stream,
/// which the 2026-07-28 specification says the server must treat as
/// cancellation.
#[tokio::test(start_paused = true)]
async fn a_sessionless_client_closing_the_calls_stream_ends_the_wait() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("never reached", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, shutdown) = in_process(&env);

    let stream = post_2026_07_28(
        &router,
        &wait_send_call(project_id, send_id, Some(modern_meta(Some("wait-1")))),
    )
    .await;
    until_calls_in_flight(&shutdown, 1).await;
    drop(stream);
    until_calls_in_flight(&shutdown, 0).await;
    gate.notify_one();
}

#[tokio::test(start_paused = true)]
async fn stopping_answers_a_sessionless_wait_then_ends_its_stream() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("partial", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, shutdown) = in_process(&env);

    let response = post_2026_07_28(
        &router,
        &wait_send_call(project_id, send_id, Some(modern_meta(Some("wait-1")))),
    )
    .await;
    until_calls_in_flight(&shutdown, 1).await;
    let stop = tokio::spawn(async move { shutdown.run().await });
    let body = tokio::time::timeout(
        Duration::from_secs(10),
        axum::body::to_bytes(response.into_body(), usize::MAX),
    )
    .await
    .expect("the stream ended after the stop")
    .unwrap();
    stop.await.unwrap();

    let text = std::str::from_utf8(&body).unwrap();
    let reply = text
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .find(|message| message["id"] == 2)
        .expect("the wait answered before its stream ended");
    assert_eq!(tool_reply(&reply)["result"]["done"], false, "{reply}");
    gate.notify_one();
}

/// One tool call from a client on protocol 2026-07-28, with a progress token
/// when given one: whether it was an error, and its JSON body.
async fn call_sessionless(
    router: &axum::Router,
    id: u64,
    name: &str,
    args: &Value,
    progress_token: Option<&str>,
) -> (bool, Value) {
    let request = tool_call(id, name, args, Some(modern_meta(progress_token)));
    let (message, _) = read_sse(post_2026_07_28(router, &request).await, id).await;
    let is_error = message["result"]["isError"].as_bool().unwrap_or(false);
    (is_error, tool_reply(&message))
}

#[tokio::test(start_paused = true)]
async fn a_sessionless_wait_is_capped_at_an_hour_with_a_progress_token_and_fifty_seconds_without() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("done at last", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, _shutdown) = in_process(&env);
    let args = json!({ "project_id": project_id, "send_id": send_id, "timeout_seconds": 100_000 });

    let started = tokio::time::Instant::now();
    let (_, without) = call_sessionless(&router, 2, "wait_send", &args, None).await;
    let elapsed = started.elapsed();
    assert_eq!(without["result"]["capped_to_seconds"], 50, "{without}");
    assert!(
        elapsed >= Duration::from_secs(50) && elapsed <= Duration::from_secs(55),
        "returned after {elapsed:?}"
    );

    let started = tokio::time::Instant::now();
    let (_, with) = call_sessionless(&router, 3, "wait_send", &args, Some("wait-3")).await;
    let elapsed = started.elapsed();
    assert_eq!(with["result"]["done"], false, "{with}");
    assert_eq!(with["result"]["capped_to_seconds"], 3_600, "{with}");
    assert!(
        elapsed >= Duration::from_hours(1) && elapsed <= Duration::from_secs(3_605),
        "returned after {elapsed:?}"
    );
    gate.notify_one();
}

/// A client without a session is held to the result budget its progress token
/// earns: the full budget with one, the budget Claude Desktop shows inline
/// without one.
#[tokio::test]
async fn a_sessionless_result_is_held_to_its_budget_with_and_without_a_progress_token() {
    let mut t = Capped::start_sessionless().await;
    for i in 0..10 {
        t.exchange(&format!("{i}-{}", "r".repeat(12_000))).await;
    }
    let project_id = t.project_id;

    let with = t
        .call_with_progress("read_conversation", json!({ "project_id": project_id }))
        .await;
    assert!(
        (45_001..=100_000).contains(&serialized_len(&with)),
        "the full budget: {} characters",
        serialized_len(&with)
    );
    assert!(with["items_omitted"].as_u64().unwrap() > 0);

    let without = t
        .call("read_conversation", json!({ "project_id": project_id }))
        .await;
    assert!(
        serialized_len(&without) <= 45_000,
        "the budget shown inline: {} characters",
        serialized_len(&without)
    );
    assert!(without["items_omitted"].as_u64().unwrap() > 0);
}

/// A client without a session that goes away before its call has answered
/// anything: the call ends, and the agent's turn runs on.
#[tokio::test(start_paused = true)]
async fn a_sessionless_call_dropped_before_any_response_ends_and_the_turn_runs_on() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("partial", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, shutdown) = in_process(&env);

    let request = wait_send_call(project_id, send_id, Some(modern_meta(None)));
    let pending = tokio::spawn(async move { post_2026_07_28(&router, &request).await });
    until_calls_in_flight(&shutdown, 1).await;
    assert!(
        !pending.is_finished(),
        "a call without a token sends no status before its answer"
    );
    let dropped = tokio::time::Instant::now();
    pending.abort();
    let _ = pending.await;
    until_calls_in_flight(&shutdown, 0).await;
    assert!(
        dropped.elapsed() < Duration::from_secs(1),
        "the call ended {:?} after its request was dropped",
        dropped.elapsed()
    );
    gate.notify_one();
    let reply = crate::ops::send::wait_send(
        &env.state,
        project_id,
        send_id,
        &WaitBudget::new(Some(5), false),
        &env.home(),
    )
    .await
    .unwrap();
    assert_eq!(reply.recipients[0].status, SendStatus::Completed);
}

/// A sessionless call stuck where the stop cannot end it, before it has sent
/// anything: the stop still returns after its grace, and the client's request
/// gets an answer rather than staying open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_ends_a_sessionless_call_that_outlives_the_grace() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    let agent = seed_antigravity_selection(&env, &project, "gemini-4-neon", "low");
    let (router, shutdown) = in_process(&env);

    // The selection change parks inside a synchronous write, where neither
    // the stop nor a dropped request can reach it.
    let barrier = env.seam(TestSeam::SelectionUpdate);
    let request = tool_call(
        2,
        "set_agent_model_and_effort",
        &json!({ "project_id": project.id, "agent_id": agent.id, "effort": "low" }),
        Some(modern_meta(Some("set-2"))),
    );
    let call = tokio::spawn(async move { post_2026_07_28(&router, &request).await.status() });
    if tokio::time::timeout(Duration::from_secs(5), barrier.entered.notified())
        .await
        .is_err()
    {
        env.clear_seam(TestSeam::SelectionUpdate);
        barrier.release.notify_one();
        panic!("the call did not reach the selection write");
    }

    let stopped = tokio::time::timeout(Duration::from_secs(10), shutdown.run()).await;
    let answered = tokio::time::timeout(Duration::from_secs(10), call).await;
    env.clear_seam(TestSeam::SelectionUpdate);
    barrier.release.notify_one();

    assert!(stopped.is_ok(), "the stop returned without the stuck call");
    let status = answered
        .expect("the client's request ended with the stop")
        .unwrap();
    assert_ne!(status.as_u16(), 200, "the call never answered");
}

#[tokio::test]
async fn regenerating_the_token_ends_a_sessionless_wait_and_refuses_the_old_token() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("partial", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let dir = tempfile::TempDir::new().unwrap();
    let (access, _secrets) = access(&env, &dir);
    access.set_port(free_port()).await.unwrap();
    let before = access.set_enabled(true).await.unwrap();
    let old = before.token.clone().unwrap();
    let client = Arc::new(connect_sessionless(&before.url, &old).await);
    let waiting = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            let Value::Object(args) = json!({
                "project_id": project_id, "send_id": send_id, "timeout_seconds": 600
            }) else {
                unreachable!()
            };
            client
                .call_tool(CallToolRequestParams::new("wait_send").with_arguments(args))
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());

    let after = access.regenerate_token().await.unwrap();
    let new = after.token.clone().unwrap();
    let answered = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .expect("the wait's request ended")
        .unwrap()
        .expect("the wait answered before the old listener stopped");
    let text = answered.content[0].as_text().unwrap().text.clone();
    let reply: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(reply["result"]["done"], false, "{reply}");

    let discover = json!({
        "jsonrpc": "2.0", "id": 1, "method": "server/discover",
        "params": { "_meta": modern_meta(None) }
    });
    let modern = [
        bearer(&old),
        (
            reqwest::header::HeaderName::from_static("mcp-protocol-version"),
            "2026-07-28".to_owned(),
        ),
        (
            reqwest::header::HeaderName::from_static("mcp-method"),
            "server/discover".to_owned(),
        ),
    ];
    assert_eq!(
        post(&after.url, &modern, &discover).await.status().as_u16(),
        401
    );
    let fresh = connect_sessionless(&after.url, &new).await;
    assert!(fresh.list_all_tools().await.is_ok(), "the new token works");

    gate.notify_one();
    fresh.cancel().await.unwrap();
    access.shut_down().await;
}

// --- the Settings lifecycle --------------------------------------------------------

/// A port nothing listens on right now.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn access(
    env: &TestEnv,
    config_dir: &tempfile::TempDir,
) -> (AgentAccess, Arc<InMemorySecretStore>) {
    let secrets = Arc::new(InMemorySecretStore::new());
    let access = AgentAccess::new(
        Some(config_dir.path().join("config.yaml")),
        Arc::clone(&secrets) as Arc<dyn SecretStore>,
        env.handle(),
        env.home(),
    );
    (access, secrets)
}

#[tokio::test]
async fn turning_access_on_creates_the_token_listens_and_is_remembered_across_launches() {
    let env = TestEnv::new();
    let dir = tempfile::TempDir::new().unwrap();
    let (access, secrets) = access(&env, &dir);
    let port = free_port();

    let status = access.status().await;
    assert!(!status.enabled && !status.listening);
    assert_eq!(status.token, None, "no token until first turned on");

    access.set_port(port).await.unwrap();
    let status = access.set_enabled(true).await.unwrap();
    assert!(status.enabled && status.listening, "{status:?}");
    assert_eq!(status.port, port);
    assert_eq!(status.url, format!("http://127.0.0.1:{port}/mcp"));
    let token = status.token.clone().unwrap();
    assert_eq!(token::load(secrets.as_ref()).unwrap(), Some(token.clone()));
    let response = post(&status.url, &[bearer(&token)], &initialize()).await;
    assert_eq!(response.status().as_u16(), 200);
    access.shut_down().await;

    // The next launch reads the setting and listens again with the same
    // token.
    let relaunched = AgentAccess::new(
        Some(dir.path().join("config.yaml")),
        secrets as Arc<dyn SecretStore>,
        env.handle(),
        env.home(),
    );
    let status = relaunched.resume().await;
    assert!(status.listening, "{status:?}");
    assert_eq!(status.token, Some(token));

    let status = relaunched.set_enabled(false).await.unwrap();
    assert!(!status.enabled && !status.listening);
    assert!(
        std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
        "turning it off frees the port"
    );
    assert!(!relaunched.resume().await.listening, "off stays off");
}

#[tokio::test]
async fn a_port_in_use_is_shown_not_fatal() {
    let env = TestEnv::new();
    let dir = tempfile::TempDir::new().unwrap();
    let (access, _secrets) = access(&env, &dir);
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();

    access.set_port(port).await.unwrap();
    let status = access.set_enabled(true).await.unwrap();
    assert!(status.enabled && !status.listening);
    assert!(
        status
            .error
            .as_deref()
            .is_some_and(|e| e.contains("already in use")),
        "{status:?}"
    );

    // Moving to a free port recovers.
    let status = access.set_port(free_port()).await.unwrap();
    assert!(status.listening && status.error.is_none(), "{status:?}");
    access.shut_down().await;
}

#[tokio::test]
async fn regenerating_the_token_refuses_the_old_one_and_ends_open_sessions() {
    let env = TestEnv::new();
    let dir = tempfile::TempDir::new().unwrap();
    let (access, _secrets) = access(&env, &dir);
    access.set_port(free_port()).await.unwrap();
    let before = access.set_enabled(true).await.unwrap();
    let old = before.token.clone().unwrap();
    let client = connect(&before.url, &old).await;

    let after = access.regenerate_token().await.unwrap();
    let new = after.token.clone().unwrap();
    assert_ne!(old, new);
    assert!(after.listening);
    assert_eq!(
        post(&after.url, &[bearer(&old)], &initialize())
            .await
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        post(&after.url, &[bearer(&new)], &initialize())
            .await
            .status()
            .as_u16(),
        200
    );
    // The session opened with the old token is gone with the old listener.
    let listed = tokio::time::timeout(Duration::from_secs(10), client.list_all_tools()).await;
    assert!(
        !matches!(listed, Ok(Ok(_))),
        "a client holding the old token is cut off"
    );
    access.shut_down().await;
}

#[tokio::test]
async fn the_port_agents_are_kept_off_follows_the_saved_setting_and_each_change() {
    let env = TestEnv::new();
    let dir = tempfile::TempDir::new().unwrap();
    let saved = free_port();
    let (access, _secrets) = access(&env, &dir);
    access.set_port(saved).await.unwrap();
    env.state
        .own_mcp_port
        .store(1, std::sync::atomic::Ordering::Relaxed);

    let (_relaunched, _secrets) = self::access(&env, &dir);
    assert_eq!(
        env.state.own_mcp_server().port,
        saved,
        "a launch reads the saved port, whether or not access is on"
    );

    let moved = free_port();
    access.set_port(moved).await.unwrap();
    assert_eq!(env.state.own_mcp_server().port, moved);
}

#[test]
fn port_zero_is_refused() {
    let env = TestEnv::new();
    let dir = tempfile::TempDir::new().unwrap();
    let (access, _secrets) = access(&env, &dir);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    assert!(runtime.block_on(access.set_port(0)).is_err());
}

// --- every tool, and stopping ------------------------------------------------------

fn tool_call(id: u64, name: &str, args: &Value, meta: Option<Value>) -> Value {
    let mut params = json!({ "name": name, "arguments": args });
    if let Some(meta) = meta {
        params["_meta"] = meta;
    }
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params })
}

/// One tool call through the in-process router: whether it was an error, and
/// its JSON body.
async fn call_in_process(
    router: &axum::Router,
    session: &str,
    id: u64,
    name: &str,
    args: &Value,
) -> (bool, Value) {
    let response = post_in_process(router, Some(session), &tool_call(id, name, args, None)).await;
    let (message, _) = read_sse(response, id).await;
    let is_error = message["result"]["isError"].as_bool().unwrap_or(false);
    (is_error, tool_reply(&message))
}

fn in_process_caller<'a>(
    router: &'a axum::Router,
    session: &'a str,
) -> impl AsyncFnMut(&str, Value) -> Value + 'a {
    let mut id = 1;
    async move |name: &str, args: Value| {
        id += 1;
        let (is_error, body) = call_in_process(router, session, id, name, &args).await;
        assert!(!is_error, "{name} failed: {body}");
        body["result"].clone()
    }
}

fn selection_project(env: &mut TestEnv) -> Project {
    let id = env.project("p");
    env.state.projects.lock().unwrap()[&id].clone()
}

fn seed_antigravity_selection(
    env: &TestEnv,
    project: &Project,
    model: &str,
    effort: &str,
) -> AgentRecord {
    crate::commands::create_agent_in_project_impl(
        &env.state,
        project.id,
        "worker",
        HarnessKind::Antigravity,
        AgentSelection {
            model: Some(model.to_owned()),
            effort: Some(effort.to_owned()),
            ..AgentSelection::default()
        },
    )
    .unwrap()
}

fn assert_saved_selection(
    env: &TestEnv,
    project: &Project,
    reply: &Value,
    model: Option<&str>,
    effort: Option<&str>,
) -> AgentRecord {
    let record: AgentRecord = serde_json::from_value(reply["result"].clone()).unwrap();
    assert_eq!(
        (record.model.as_deref(), record.effort.as_deref()),
        (model, effort)
    );
    let saved = project
        .list_agents()
        .unwrap()
        .into_iter()
        .find(|a| a.id == record.id)
        .unwrap();
    assert_eq!(record, crate::ops::read::as_reported(saved.clone()));
    assert_eq!(env.state.agents_by_id.lock().unwrap()[&record.id], saved);
    record
}

fn backdate_registry(project: &Project) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(&project.registry_path)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
}

fn registry_snapshot(project: &Project) -> (Vec<u8>, std::time::SystemTime) {
    let path = &project.registry_path;
    (
        std::fs::read(path).unwrap(),
        path.metadata().unwrap().modified().unwrap(),
    )
}

const CARBON_EFFORT_ERROR: &str = "Model \"gemini-4-carbon\" does not accept effort \"xhigh\". Accepted levels: low, medium, high.";

#[tokio::test]
async fn mcp_selection_create_inherits_before_trimming_and_repairs_defaults() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    let update_default = |effort: Option<&str>| {
        let mut prefs = env.state.preferences.lock().unwrap();
        let settings = prefs
            .agent_defaults
            .get_mut(&HarnessKind::Antigravity)
            .unwrap();
        settings.default_model = Some("gemini-4-carbon".to_owned());
        settings.default_effort = effort.map(str::to_owned);
        settings.effort_choices = vec!["xhigh".to_owned()];
    };
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    for (i, (name, default, input, expected_model, expected_effort)) in [
        (
            "omitted",
            Some("xhigh"),
            json!({}),
            Some("gemini-4-carbon"),
            Some("high"),
        ),
        (
            "null",
            Some("xhigh"),
            json!({"model": null, "effort": null}),
            Some("gemini-4-carbon"),
            Some("high"),
        ),
        (
            "blank",
            Some("high"),
            json!({"model": "   ", "effort": "   "}),
            None,
            None,
        ),
        ("unset", None, json!({}), Some("gemini-4-carbon"), None),
        (
            "padded",
            Some("xhigh"),
            json!({"model": " gemini-4-carbon ", "effort": " medium "}),
            Some("gemini-4-carbon"),
            Some("medium"),
        ),
        (
            "no-axis",
            Some("high"),
            json!({"model": "gemini-pro-orchestrator"}),
            Some("gemini-pro-orchestrator"),
            None,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        update_default(default);
        let mut args = json!({"project_id": project.id, "name": name, "harness": "antigravity"});
        args.as_object_mut()
            .unwrap()
            .extend(input.as_object().unwrap().clone());
        let (is_error, body) =
            call_in_process(&router, &session, 2 + i as u64, "create_agent", &args).await;
        assert!(!is_error, "{name}: {body}");
        let record = assert_saved_selection(&env, &project, &body, expected_model, expected_effort);
        if name == "omitted" {
            assert_eq!(record.effort_choices, ["xhigh", "high"]);
        }
    }
}

#[tokio::test]
async fn mcp_selection_rejects_explicit_incompatible_effort_without_writing() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    let original = seed_antigravity_selection(&env, &project, "gemini-4-carbon", "high");
    backdate_registry(&project);
    let before = registry_snapshot(&project);
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;

    for (i, (tool, args, message)) in [
        ("create_agent", json!({"project_id": project.id, "name": "rejected", "harness": "antigravity", "model": " gemini-4-carbon ", "effort": " xhigh "}), CARBON_EFFORT_ERROR),
        ("set_agent_model_and_effort", json!({"project_id": project.id, "agent_id": original.id, "effort": "xhigh"}), CARBON_EFFORT_ERROR),
        ("set_agent_model_and_effort", json!({"project_id": project.id, "agent_id": original.id, "model": "gemini-pro-orchestrator", "effort": "high"}), "Model \"gemini-pro-orchestrator\" takes no effort level."),
    ].into_iter().enumerate() {
        let (is_error, body) = call_in_process(&router, &session, i as u64 + 2, tool, &args).await;
        assert!(is_error, "{tool} accepted an incompatible effort");
        assert_eq!(body["code"], "invalid_argument");
        assert_eq!(body["message"], message);
        assert_eq!(registry_snapshot(&project), before);
        assert_eq!(project.list_agents().unwrap().as_slice(), std::slice::from_ref(&original));
        let cached = env.state.agents_by_id.lock().unwrap();
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[&original.id], original);
        assert!(env.sync.roster_changed.lock().unwrap().is_empty());
    }
}

/// `null` takes Settings' limit on a create and clears the limit on a change,
/// and only the arguments a client sends can tell the two apart from a field it
/// left out.
#[tokio::test]
async fn the_compaction_limit_tells_null_blank_and_omitted_apart_in_both_tools() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    env.state
        .preferences
        .lock()
        .unwrap()
        .agent_defaults
        .get_mut(&HarnessKind::ClaudeCode)
        .unwrap()
        .default_compaction_limit = Some("500k".to_owned());
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let mut id = 2;
    let mut agent = Value::Null;
    for (value, expected) in [
        (None, "500k"),
        (Some(Value::Null), "500k"),
        (Some(json!("")), "auto"),
        (Some(json!("300k")), "300k"),
    ] {
        let mut args = json!({"project_id": project.id, "name": format!("a{id}"), "harness": "claude_code", "model": "sonnet"});
        if let Some(value) = &value {
            args["compaction_limit"] = value.clone();
        }
        let (is_error, body) = call_in_process(&router, &session, id, "create_agent", &args).await;
        assert!(!is_error, "{body}");
        assert_eq!(body["result"]["compaction_limit"], expected, "{value:?}");
        agent = body["result"]["id"].clone();
        id += 1;
    }
    // The last agent holds 300k.
    for (value, expected) in [
        (None, "300k"),
        (Some(json!("500k")), "500k"),
        (Some(Value::Null), "auto"),
        (Some(json!("1m")), "1m"),
        (Some(json!(" ")), "auto"),
    ] {
        let mut args = json!({"project_id": project.id, "agent_id": agent, "effort": "high"});
        if let Some(value) = &value {
            args["compaction_limit"] = value.clone();
        }
        let (is_error, body) =
            call_in_process(&router, &session, id, "set_agent_model_and_effort", &args).await;
        assert!(!is_error, "{body}");
        assert_eq!(body["result"]["compaction_limit"], expected, "{value:?}");
        id += 1;
    }
}

#[tokio::test]
async fn a_change_answers_with_the_record_and_a_warning_only_when_there_is_one() {
    let mut env = TestEnv::new();
    let project_id = env.project("p");
    let agent_id = env.agent(project_id, "a");
    env.state.context.note_live(
        agent_id,
        chrono::Utc::now(),
        &crate::ops::test_support::turn_usage(320_000, Some(1_000_000)),
    );
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let mut id = 1;
    let mut change = async |args: Value| {
        id += 1;
        let mut full = json!({ "project_id": project_id, "agent_id": agent_id });
        full.as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        call_in_process(&router, &session, id, "set_agent_model_and_effort", &full).await
    };

    let (_, roomy) = change(json!({ "model": "sonnet" })).await;
    assert_eq!(roomy["result"]["compaction_limit"], "1m", "{roomy}");
    assert!(roomy["result"].get("warning").is_none(), "{roomy}");

    let (is_error, refused) = change(json!({ "compaction_limit": "300k" })).await;
    assert!(is_error, "{refused}");
    assert_eq!(refused["code"], "invalid_argument", "{refused}");
    assert_eq!(
        refused["message"],
        "Compaction limit 300k is 300,000 tokens, which is not larger than the conversation's \
         current size of 320,000 tokens. The lowest limit that can be set now is 400k. Nothing \
         changed."
    );

    let (_, warned) = change(json!({ "model": "claude-sonnet-4-6" })).await;
    assert_eq!(warned["result"]["model"], "claude-sonnet-4-6", "{warned}");
    assert_eq!(warned["result"]["compaction_limit"], "auto", "{warned}");
    assert_eq!(
        warned["result"]["warning"],
        "The conversation is 320,000 tokens and the compaction limit on claude-sonnet-4-6 is \
         200,000, so Claude Code may replace older messages with a summary on the next message."
    );
}

#[test]
fn list_agents_explains_the_limit_and_the_share_of_it_in_use() {
    let tool = super::tools::catalog()
        .into_iter()
        .find(|tool| tool.name == "list_agents")
        .unwrap();
    let description = tool.description.as_deref().unwrap();
    for part in [
        "{used_tokens, window_tokens, window_fraction, compaction_limit_tokens, \
         compaction_limit_fraction}",
        "compaction_limit is the setting in effect, auto while the agent's model cannot take its \
         saved size",
        "Each harness compacts a little before that share reaches 1, and above 1 the conversation \
         is larger than the limit",
    ] {
        assert!(description.contains(part), "missing: {part}\n{description}");
    }
}

#[tokio::test]
async fn mcp_selection_empty_update_leaves_an_incompatible_pair_untouched() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    let original = seed_antigravity_selection(&env, &project, "gemini-4-carbon", "xhigh");
    backdate_registry(&project);
    let before = registry_snapshot(&project);
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let (is_error, body) = call_in_process(
        &router,
        &session,
        2,
        "set_agent_model_and_effort",
        &json!({"project_id": project.id, "agent_id": original.id}),
    )
    .await;
    assert!(!is_error, "{body}");
    assert_eq!(
        assert_saved_selection(
            &env,
            &project,
            &body,
            Some("gemini-4-carbon"),
            Some("xhigh")
        ),
        original
    );
    assert!(
        registry_snapshot(&project) == before,
        "an empty update must not rewrite the file"
    );
    assert!(env.sync.roster_changed.lock().unwrap().is_empty());
}

#[tokio::test]
async fn mcp_selection_applies_codex_and_claude_effort_limits() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    {
        let mut preferences = env.state.preferences.lock().unwrap();
        preferences
            .agent_defaults
            .get_mut(&HarnessKind::Codex)
            .unwrap()
            .default_effort = Some("ultra".to_owned());
        preferences
            .agent_defaults
            .get_mut(&HarnessKind::ClaudeCode)
            .unwrap()
            .default_effort = Some("xhigh".to_owned());
    }
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    for (i, (harness, model, unsupported, accepted, expected)) in [
        (
            "codex",
            "gpt-6-luna",
            "ultra",
            "low, medium, high, xhigh, max",
            "max",
        ),
        (
            "claude_code",
            "claude-sonnet-4-6",
            "xhigh",
            "low, medium, high, max",
            "high",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let before = registry_snapshot(&project);
        let mut args = json!({"project_id": project.id, "name": harness, "harness": harness, "model": model, "effort": unsupported});
        let call_id = 20 + 5 * i as u64;
        let (is_error, body) =
            call_in_process(&router, &session, call_id, "create_agent", &args).await;
        assert!(is_error, "{body}");
        assert_eq!(body["code"], "invalid_argument");
        assert_eq!(
            body["message"],
            format!(
                "Model {model:?} does not accept effort {unsupported:?}. Accepted levels: {accepted}."
            )
        );
        assert_eq!(registry_snapshot(&project), before);

        args.as_object_mut().unwrap().remove("effort");
        let (is_error, body) =
            call_in_process(&router, &session, call_id + 1, "create_agent", &args).await;
        assert!(!is_error, "{body}");
        let agent = assert_saved_selection(&env, &project, &body, Some(model), Some(expected));

        let compatible = if harness == "codex" {
            "gpt-6.2-sol"
        } else {
            "sonnet"
        };
        let update = json!({"project_id": project.id, "agent_id": agent.id, "model": compatible, "effort": unsupported});
        let (is_error, body) = call_in_process(
            &router,
            &session,
            call_id + 2,
            "set_agent_model_and_effort",
            &update,
        )
        .await;
        assert!(!is_error, "{body}");
        assert_saved_selection(&env, &project, &body, Some(compatible), Some(unsupported));

        let update = json!({"project_id": project.id, "agent_id": agent.id, "model": model});
        let (is_error, body) = call_in_process(
            &router,
            &session,
            call_id + 3,
            "set_agent_model_and_effort",
            &update,
        )
        .await;
        assert!(!is_error, "{body}");
        assert_saved_selection(&env, &project, &body, Some(model), Some(expected));
    }
}

#[tokio::test]
async fn mcp_validates_claude_extended_context_models_without_rewriting_the_id() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    for (index, (model, unsupported)) in [
        ("claude-opus-4-6[1m]", "xhigh"),
        ("claude-sonnet-4-6[1m]", "xhigh"),
        ("opus[1m]", "ultra"),
        ("sonnet[1m]", "ultra"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = json!({"project_id": project.id, "name": format!("worker-{index}"), "harness": "claude_code", "model": model, "effort": unsupported});
        let id = 10 + 2 * index as u64;
        let (is_error, body) = call_in_process(&router, &session, id, "create_agent", &args).await;
        assert!(is_error, "{body}");
        assert_eq!(body["code"], "invalid_argument");
        let accepted = if unsupported == "xhigh" {
            "low, medium, high, max"
        } else {
            "low, medium, high, xhigh, max"
        };
        assert_eq!(
            body["message"],
            format!(
                "Model {model:?} does not accept effort {unsupported:?}. Accepted levels: {accepted}."
            )
        );
        args["effort"] = json!("max");
        let (is_error, body) =
            call_in_process(&router, &session, id + 1, "create_agent", &args).await;
        assert!(!is_error, "{body}");
        assert_saved_selection(&env, &project, &body, Some(model), Some("max"));
    }

    let (is_error, body) = call_in_process(
        &router,
        &session,
        20,
        "create_agent",
        &json!({"project_id": project.id, "name": "custom", "harness": "claude_code", "model": "custom-claude[1m]", "effort": "ultra"}),
    )
    .await;
    assert!(!is_error, "{body}");
    assert_saved_selection(
        &env,
        &project,
        &body,
        Some("custom-claude[1m]"),
        Some("ultra"),
    );
}

#[tokio::test]
async fn mcp_refuses_an_effort_only_change_to_persistent_on_astra() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    let original = crate::commands::create_agent_in_project_impl(
        &env.state,
        project.id,
        "worker",
        HarnessKind::Codex,
        AgentSelection {
            model: Some("gpt-6.3-astra".to_owned()),
            effort: Some("max".to_owned()),
            ..AgentSelection::default()
        },
    )
    .unwrap();
    backdate_registry(&project);
    let before = registry_snapshot(&project);
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let (is_error, body) = call_in_process(
        &router,
        &session,
        2,
        "set_agent_model_and_effort",
        &json!({"project_id": project.id, "agent_id": original.id, "effort": "persistent"}),
    )
    .await;
    assert!(is_error, "{body}");
    assert_eq!(body["code"], "invalid_argument");
    assert_eq!(
        body["message"],
        "Switchboard restricts effort \"persistent\" for model \"gpt-6.3-astra\" over MCP. Accepted levels: low, medium, high, xhigh, max, ultra."
    );
    assert_eq!(registry_snapshot(&project), before);
    assert_eq!(
        env.state.agents_by_id.lock().unwrap()[&original.id],
        original
    );
}

#[tokio::test]
async fn mcp_selection_updates_distinguish_kept_set_and_cleared_effort() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    let original = seed_antigravity_selection(&env, &project, "gemini-4-neon", "xhigh");
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;

    for (i, (patch, model, effort)) in [
        (
            json!({"model": " gemini-4-carbon "}),
            Some("gemini-4-carbon"),
            Some("high"),
        ),
        (
            json!({"effort": " medium "}),
            Some("gemini-4-carbon"),
            Some("medium"),
        ),
        (json!({"effort": null}), Some("gemini-4-carbon"), None),
        (json!({}), Some("gemini-4-carbon"), None),
        (
            json!({"model": "gemini-4-neon"}),
            Some("gemini-4-neon"),
            None,
        ),
        (
            json!({"effort": "high"}),
            Some("gemini-4-neon"),
            Some("high"),
        ),
        (
            json!({"model": "gemini-pro-orchestrator"}),
            Some("gemini-pro-orchestrator"),
            None,
        ),
        (
            json!({"model": "gemini-4-carbon", "effort": "low"}),
            Some("gemini-4-carbon"),
            Some("low"),
        ),
        (json!({"effort": "  "}), Some("gemini-4-carbon"), None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = json!({"project_id": project.id, "agent_id": original.id});
        args.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let (is_error, body) = call_in_process(
            &router,
            &session,
            2 + i as u64,
            "set_agent_model_and_effort",
            &args,
        )
        .await;
        assert!(!is_error, "{patch}: {body}");
        assert_saved_selection(&env, &project, &body, model, effort);
    }
}

#[tokio::test]
async fn mcp_selection_claude_and_codex_keep_harness_native_inputs() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    for (id, harness) in [(2, "claude_code"), (4, "codex")] {
        let (is_error, body) = call_in_process(&router, &session, id, "create_agent", &json!({"project_id": project.id, "name": harness, "harness": harness, "model": "gemini-4-carbon", "effort": "xhigh"})).await;
        assert!(!is_error, "{body}");
        let record = assert_saved_selection(
            &env,
            &project,
            &body,
            Some("gemini-4-carbon"),
            Some("xhigh"),
        );
        let (is_error, body) = call_in_process(
            &router,
            &session,
            id + 1,
            "set_agent_model_and_effort",
            &json!({"project_id": project.id, "agent_id": record.id, "effort": "max"}),
        )
        .await;
        assert!(!is_error, "{body}");
        assert_saved_selection(&env, &project, &body, Some("gemini-4-carbon"), Some("max"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_selection_validates_after_the_concurrent_window_write() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    let original = seed_antigravity_selection(&env, &project, "gemini-4-neon", "low");
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;

    let barrier = env.seam(TestSeam::SelectionUpdate);
    let state = Arc::clone(&env.state);
    let agent_id = original.id;
    let window = tokio::task::spawn_blocking(move || {
        crate::commands::change_agent_selection_impl(
            &state,
            agent_id,
            &SelectionChanges {
                model: SelectionChange::set("gemini-4-carbon"),
                ..SelectionChanges::default()
            },
        )
    });
    let wait_limit = Duration::from_secs(5);
    if tokio::time::timeout(wait_limit, barrier.entered.notified())
        .await
        .is_err()
    {
        env.clear_seam(TestSeam::SelectionUpdate);
        barrier.release.notify_one();
        panic!("the window did not reach its locked merge");
    }
    let before_lock = env.seam(TestSeam::BeforeSelectionLock);
    let args = json!({"project_id": project.id, "agent_id": agent_id, "effort": "xhigh"});
    let mcp = tokio::spawn(async move {
        call_in_process(&router, &session, 2, "set_agent_model_and_effort", &args).await
    });
    let finished_while_locked = tokio::time::timeout(wait_limit, before_lock.entered.notified())
        .await
        .map(|()| mcp.is_finished());
    env.clear_seam(TestSeam::BeforeSelectionLock);
    env.clear_seam(TestSeam::SelectionUpdate);
    barrier.release.notify_one();
    assert!(
        !finished_while_locked.expect("MCP did not reach the selection write lock"),
        "MCP finished while the window still held the selection write lock"
    );
    let window_record = window.await.unwrap().unwrap();
    let (is_error, body) = mcp.await.unwrap();
    assert!(is_error, "the latest model is Carbon, not Neon: {body}");
    assert_eq!(body["code"], "invalid_argument");
    assert_eq!(body["message"], CARBON_EFFORT_ERROR);
    assert_eq!(window_record.model.as_deref(), Some("gemini-4-carbon"));
    assert_eq!(window_record.effort.as_deref(), Some("low"));
    assert_eq!(
        project.list_agents().unwrap().as_slice(),
        std::slice::from_ref(&window_record)
    );
    assert_eq!(
        env.state.agents_by_id.lock().unwrap()[&agent_id],
        window_record
    );
    assert!(env.sync.roster_changed.lock().unwrap().is_empty());
}

#[tokio::test]
async fn mcp_selection_window_model_only_write_keeps_the_effort_mcp_saved() {
    let mut env = TestEnv::new();
    let project = selection_project(&mut env);
    let original = seed_antigravity_selection(&env, &project, "gemini-4-neon", "low");
    let window_change = SelectionChanges {
        model: SelectionChange::set("gemini-4-carbon"),
        ..SelectionChanges::default()
    };
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let (is_error, body) = call_in_process(
        &router,
        &session,
        2,
        "set_agent_model_and_effort",
        &json!({"project_id": project.id, "agent_id": original.id, "effort": "xhigh"}),
    )
    .await;
    assert!(!is_error, "{body}");
    assert_saved_selection(&env, &project, &body, Some("gemini-4-neon"), Some("xhigh"));
    let saved =
        crate::commands::change_agent_selection_impl(&env.state, original.id, &window_change)
            .unwrap();
    assert_eq!(
        (saved.model.as_deref(), saved.effort.as_deref()),
        (Some("gemini-4-carbon"), Some("xhigh"))
    );
    assert_eq!(
        project.list_agents().unwrap().as_slice(),
        std::slice::from_ref(&saved)
    );
}

#[tokio::test]
async fn a_stopping_server_refuses_new_calls_but_lets_cancels_through() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let (router, shutdown) = in_process(&env);
    let session = open_session(&router).await;

    shutdown.begin();
    let (is_error, body) = call_in_process(
        &router,
        &session,
        2,
        "create_agent",
        &json!({ "project_id": project_id, "name": "late", "harness": "claude_code" }),
    )
    .await;
    assert!(is_error, "{body}");
    assert!(body["message"].as_str().unwrap().contains("turning off"));
    assert_eq!(
        crate::commands::list_project_agents_readonly_impl(&env.state, project_id)
            .unwrap()
            .len(),
        1,
        "nothing was created"
    );

    let (is_error, body) = call_in_process(
        &router,
        &session,
        3,
        "stop_agent",
        &json!({ "project_id": project_id, "agent_id": agent_id }),
    )
    .await;
    assert!(!is_error, "a cancel still goes through: {body}");
}

#[tokio::test]
async fn a_send_waiting_on_the_window_when_the_server_stops_sends_nothing() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let (env, sync, _window, mut requests) = env.with_window(Duration::from_mins(1));
    let (router, shutdown) = in_process(&env);
    let session = open_session(&router).await;

    let call = {
        let router = router.clone();
        let session = session.clone();
        tokio::spawn(async move {
            call_in_process(
                &router,
                &session,
                2,
                "send",
                &json!({ "project_id": project_id, "recipients": [agent_id], "text": "hi" }),
            )
            .await
        })
    };
    // The send is waiting for the window's answer, which never comes.
    let _held = requests.recv().await.unwrap();
    shutdown.run().await;

    let (is_error, body) = call.await.unwrap();
    assert!(is_error, "{body}");
    assert!(
        body["message"].as_str().unwrap().contains("shutting down"),
        "{body}"
    );
    assert!(
        crate::state::lock(&env.adapter.prompts).is_empty(),
        "nothing was dispatched"
    );
    assert_eq!(
        sync.pending_requests(),
        0,
        "the window request was withdrawn"
    );
}

async fn workflow_env() -> (TestEnv, ProjectId, Vec<AgentId>) {
    let mut env = TestEnv::new().with_prompts_and_workflows();
    std::fs::write(
        env.prompts_dir().join("greet.md"),
        crate::ops::test_support::GREET_PROMPT,
    )
    .unwrap();
    std::fs::write(
        env.workflows_dir().join("pair.yaml"),
        crate::ops::test_support::PAIR_WORKFLOW,
    )
    .unwrap();
    env.state.prompts.sync().await;
    let project_id = env.project("proj");
    let agents: Vec<AgentId> = ["coder", "r1", "r2"]
        .iter()
        .map(|n| env.agent(project_id, n))
        .collect();
    // coder has a session, so a compaction's gates pass.
    env.seed_claude_turn(project_id, agents[0], "seeded", "s0");
    (env, project_id, agents)
}

fn pair_inputs(agents: &[AgentId]) -> Value {
    json!({ "coder": agents[0], "reviewers": [agents[1], agents[2]], "who": "bob" })
}

#[tokio::test]
async fn a_workflow_start_waiting_on_the_window_when_the_server_stops_starts_no_run() {
    let (env, project_id, agents) = workflow_env().await;
    let (env, sync, _window, mut requests) = env.with_window(Duration::from_mins(1));
    env.state.prompts.sync().await;
    let (router, shutdown) = in_process(&env);
    let session = open_session(&router).await;

    let call = {
        let router = router.clone();
        let session = session.clone();
        let inputs = pair_inputs(&agents);
        tokio::spawn(async move {
            call_in_process(
                &router,
                &session,
                2,
                "run_workflow",
                &json!({ "project_id": project_id, "name": "pair", "inputs": inputs }),
            )
            .await
        })
    };
    let held = requests.recv().await.unwrap();
    shutdown.run().await;

    let (is_error, body) = call.await.unwrap();
    assert!(is_error, "{body}");
    // The window's answer arriving late starts nothing either.
    assert!(!sync.acknowledge(
        held.request_id,
        crate::ops::desktop_sync::SyncAck::Ready {
            listening_agents: agents.clone(),
        }
    ));
    assert!(
        crate::state::lock(&env.state.workflow_runs).is_empty(),
        "no run was registered"
    );
    assert!(crate::state::lock(&env.adapter.prompts).is_empty());
}

#[tokio::test]
async fn turning_access_off_when_the_setting_cannot_be_saved_still_stops_it() {
    let env = TestEnv::new();
    let dir = tempfile::TempDir::new().unwrap();
    let (access, _secrets) = access(&env, &dir);
    let port = free_port();
    access.set_port(port).await.unwrap();
    assert!(access.set_enabled(true).await.unwrap().listening);

    // The settings file can no longer be written: a folder stands in its place.
    let path = dir.path().join("config.yaml");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();

    let status = access.set_enabled(false).await.unwrap();
    assert!(!status.enabled && !status.listening, "{status:?}");
    assert!(
        status
            .error
            .as_deref()
            .is_some_and(|e| e.contains("couldn't be saved")),
        "{status:?}"
    );
    assert!(
        std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
        "the port is free"
    );
}

#[tokio::test(start_paused = true)]
async fn a_kept_alive_forward_waits_for_a_busy_source_with_progress_every_minute() {
    let mut env = TestEnv::new();
    let project_id = env.project("p");
    let source = env.agent(project_id, "src");
    let recipient = env.agent(project_id, "r");
    let env = env.restart();
    let gate = Arc::new(Notify::new());
    env.adapter
        .push(Script::parked("the source's answer", &gate));
    send_in_process(&env, project_id, source).await;
    await_turn_running(&env.state, source).await;
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;

    let release = Arc::clone(&gate);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(450)).await;
        release.notify_one();
    });
    let response = post_in_process(
        &router,
        Some(&session),
        &tool_call(
            2,
            "forward",
            &json!({
                "project_id": project_id,
                "sources": [{ "project_id": project_id, "agent_id": source }],
                "recipients": [recipient],
                "timeout_seconds": 900
            }),
            Some(json!({ "progressToken": "forward-1" })),
        ),
    )
    .await;
    let (message, progress) = read_sse(response, 2).await;

    let reply = tool_reply(&message);
    assert_eq!(
        reply["result"]["recipients"][0]["status"], "accepted",
        "{reply}"
    );
    assert_eq!(progress, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    let send_id: SendId = reply["result"]["send_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    crate::ops::send::wait_send(
        &env.state,
        project_id,
        send_id,
        &WaitBudget::new(Some(30), false),
        &env.home(),
    )
    .await
    .unwrap();
    let prompts = crate::state::lock(&env.adapter.prompts).clone();
    assert!(
        prompts.last().unwrap().contains("the source's answer"),
        "the recipient was sent the source's finished answer: {prompts:?}"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One scenario followed through: two parallel sends, then removing the agent that was busy; linear.
async fn wait_any_send_returns_when_the_first_send_finishes_and_a_busy_agent_is_not_removed() {
    let (env, project_id, agents) = workflow_env().await;
    let (coder, r1) = (agents[0], agents[1]);
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("partial", &gate));
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let mut id = 1;
    let mut call = async |name: &str, args: Value| -> (bool, Value) {
        id += 1;
        call_in_process(&router, &session, id, name, &args).await
    };

    let (_, slow) = call(
        "send",
        json!({ "project_id": project_id, "recipients": [coder], "text": "work" }),
    )
    .await;
    await_turn_running(&env.state, coder).await;
    let (_, quick) = call(
        "send",
        json!({ "project_id": project_id, "recipients": [r1], "text": "go" }),
    )
    .await;
    let slow_id = slow["result"]["send_id"].clone();
    let quick_id = quick["result"]["send_id"].clone();

    let (is_error, body) = call(
        "wait_any_send",
        json!({
            "project_id": project_id,
            "send_ids": [slow_id, quick_id, slow_id],
            "timeout_seconds": 10
        }),
    )
    .await;
    assert!(!is_error, "{body}");
    let reply = &body["result"];
    assert_eq!(reply["any_done"], true, "{reply}");
    let sends = reply["sends"].as_array().unwrap();
    assert_eq!(sends.len(), 2, "each send once, in the order given");
    assert_eq!(sends[0]["send_id"], slow_id);
    assert_eq!(sends[0]["done"], false);
    assert_eq!(sends[0]["recipients"][0]["status"], "running");
    assert_eq!(sends[1]["done"], true);
    assert_eq!(sends[1]["recipients"][0]["text"], "ack: go");

    // The running agent's text so far, without a separate read. Content wakes
    // no waiter, so look until the chunk has landed.
    let mut recent = Value::Null;
    for _ in 0..50 {
        let (_, body) = call(
            "wait_send",
            json!({ "project_id": project_id, "send_id": slow_id, "timeout_seconds": 0 }),
        )
        .await;
        recent = body["result"]["recipients"][0]["recent_text"].clone();
        if !recent.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(recent, "partial");

    let (is_error, body) = call(
        "remove_agent",
        json!({ "project_id": project_id, "agent_id": coder }),
    )
    .await;
    assert!(is_error, "an agent mid-turn is not removed: {body}");
    assert_eq!(body["code"], "agent_busy");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("cancel_send") && !m.contains("stop_agent")),
        "{body}"
    );
    assert_eq!(
        env.state.ledger.send(uuid(&slow_id)).unwrap().recipients[0].status,
        SendStatus::Running,
        "and its turn is untouched"
    );

    gate.notify_one();
    let (_, body) = call(
        "wait_send",
        json!({ "project_id": project_id, "send_id": slow_id, "timeout_seconds": 10 }),
    )
    .await;
    assert_eq!(body["result"]["done"], true);
    let (is_error, body) = call(
        "remove_agent",
        json!({ "project_id": project_id, "agent_id": coder }),
    )
    .await;
    assert!(!is_error, "{body}");
    assert_eq!(body["result"]["name"], "coder");
    let (_, body) = call("list_agents", json!({ "project_id": project_id })).await;
    assert!(
        body["result"]
            .as_array()
            .unwrap()
            .iter()
            .all(|agent| uuid(&agent["id"]) != coder),
        "the removed agent is gone from the roster: {body}"
    );
    let (is_error, body) = call(
        "send",
        json!({ "project_id": project_id, "recipients": [coder], "text": "still there?" }),
    )
    .await;
    assert!(is_error, "a send to the removed agent is refused: {body}");
    assert_eq!(body["code"], "unknown_recipient");
}

#[tokio::test]
async fn no_agent_is_removed_while_a_workflow_runs_in_its_project() {
    let (env, project_id, agents) = workflow_env().await;
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("greeting", &gate));
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;

    let (is_error, body) = call_in_process(
        &router,
        &session,
        2,
        "run_workflow",
        &json!({ "project_id": project_id, "name": "pair", "inputs": pair_inputs(&agents) }),
    )
    .await;
    assert!(!is_error, "{body}");
    await_turn_running(&env.state, agents[0]).await;
    // r2 is idle, but a later step of the run may send to it.
    let (is_error, body) = call_in_process(
        &router,
        &session,
        3,
        "remove_agent",
        &json!({ "project_id": project_id, "agent_id": agents[2] }),
    )
    .await;
    assert!(is_error, "{body}");
    assert_eq!(body["code"], "agent_busy");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("workflow")),
        "{body}"
    );
    gate.notify_one();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One call per tool, in the order an orchestrator would use them; linear.
async fn every_tool_answers_a_valid_call_through_the_server() {
    let (env, project_id, agents) = workflow_env().await;
    let (coder, r1, r2) = (agents[0], agents[1], agents[2]);
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let second_dir = tempfile::TempDir::new().unwrap();
    let mut called: Vec<String> = Vec::new();
    let mut id = 1;
    let mut call = async |name: &str, args: Value| -> Value {
        id += 1;
        called.push(name.to_owned());
        let (is_error, body) = call_in_process(&router, &session, id, name, &args).await;
        assert!(!is_error, "{name} failed: {body}");
        body["result"].clone()
    };

    let projects = call("list_projects", json!({})).await;
    assert_eq!(uuid(&projects[0]["id"]), project_id);
    // No account has reported in a test state, and no Codex CLI runs here.
    assert_eq!(call("get_usage", json!({})).await, json!([]));
    assert_eq!(
        call("list_agents", json!({ "project_id": project_id }))
            .await
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let second = call(
        "create_project",
        json!({ "name": "second", "directory": second_dir.path() }),
    )
    .await;
    let renamed = call(
        "rename_project",
        json!({ "project_id": second["id"], "name": "renamed" }),
    )
    .await;
    assert_eq!(renamed["name"], "renamed");
    let archived = call("archive_project", json!({ "project_id": second["id"] })).await;
    assert_eq!(archived["archived"], true);
    let restored = call("unarchive_project", json!({ "project_id": second["id"] })).await;
    assert_eq!(restored["archived"], false);
    let extra = call(
        "create_agent",
        json!({ "project_id": project_id, "name": "extra", "harness": "codex" }),
    )
    .await;
    assert_eq!(extra["harness"], "codex");
    let extra = call(
        "rename_agent",
        json!({ "project_id": project_id, "agent_id": extra["id"], "name": "extra2" }),
    )
    .await;
    assert_eq!(extra["name"], "extra2");
    let selected = call(
        "set_agent_model_and_effort",
        json!({ "project_id": project_id, "agent_id": coder, "model": "sonnet" }),
    )
    .await;
    assert_eq!(selected["model"], "sonnet");
    let prompts = call("list_prompts", json!({})).await;
    assert!(
        prompts
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "greet")
    );
    let greet = call(
        "read_prompt",
        json!({ "provider": "local", "name": "greet", "args": { "who": "bob" } }),
    )
    .await;
    assert_eq!(greet["template"]["text"], "Hi {{ who }}\n");
    assert_eq!(greet["rendered"]["text"], "Hi bob");
    assert!(greet.get("template_note").is_none(), "{greet}");
    let workflows = call("list_workflows", json!({})).await;
    assert!(
        workflows
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["name"] == "pair")
    );
    call(
        "describe_workflow",
        json!({ "project_id": project_id, "name": "pair" }),
    )
    .await;

    let receipt = call(
        "send",
        json!({ "project_id": project_id, "recipients": [coder], "text": "hi" }),
    )
    .await;
    let send_id = receipt["send_id"].clone();
    let waited = call(
        "wait_send",
        json!({ "project_id": project_id, "send_id": send_id, "timeout_seconds": 10 }),
    )
    .await;
    assert_eq!(waited["done"], true);
    assert_eq!(waited["recipients"][0]["text"], "ack: hi");
    let page = call(
        "read_reply",
        json!({ "project_id": project_id, "send_id": send_id, "agent_id": coder }),
    )
    .await;
    assert_eq!(page["text"], "ack: hi");
    let compacted = call(
        "compact_agent",
        json!({ "project_id": project_id, "agent_id": coder }),
    )
    .await;
    let waited = call(
        "wait_send",
        json!({ "project_id": project_id, "send_id": compacted["send_id"], "timeout_seconds": 10 }),
    )
    .await;
    assert_eq!(waited["done"], true);
    assert_eq!(waited["recipients"][0]["status"], "completed");
    let output = call(
        "read_latest_reply",
        json!({ "project_id": project_id, "agent_id": coder }),
    )
    .await;
    assert_eq!(output["status"], "completed");
    assert_eq!(
        output["text"], "ack: hi",
        "the compaction did not replace the latest answer"
    );
    let conversation = call("read_conversation", json!({ "project_id": project_id })).await;
    assert!(!conversation["items"].as_array().unwrap().is_empty());
    let forked = call(
        "fork_agent",
        json!({ "project_id": project_id, "agent_id": coder, "text": "aside" }),
    )
    .await;
    let fork_id = uuid(&forked["fork"]["id"]);
    assert_eq!(forked["fork"]["name"], "coder-fork");
    assert_eq!(forked["recipients"][0]["status"], "accepted");
    let waited = call(
        "wait_send",
        json!({ "project_id": project_id, "send_id": forked["send_id"], "timeout_seconds": 10 }),
    )
    .await;
    assert_eq!(waited["done"], true);
    assert_eq!(waited["recipients"][0]["text"], "ack: aside");
    let forks_output = call(
        "read_latest_reply",
        json!({ "project_id": project_id, "agent_id": fork_id }),
    )
    .await;
    assert_eq!(forks_output["text"], "ack: aside");
    let both = call(
        "wait_any_send",
        json!({
            "project_id": project_id,
            "send_ids": [send_id, forked["send_id"]],
            "timeout_seconds": 10
        }),
    )
    .await;
    assert_eq!(both["any_done"], true);
    assert_eq!(both["sends"][1]["recipients"][0]["text"], "ack: aside");
    let removed = call(
        "remove_agent",
        json!({ "project_id": project_id, "agent_id": fork_id }),
    )
    .await;
    assert_eq!(removed["name"], "coder-fork");
    let listed = call("list_agents", json!({ "project_id": project_id })).await;
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .all(|agent| uuid(&agent["id"]) != fork_id),
        "the removed fork is gone from the roster: {listed}"
    );

    // A source in the call's own project needs no project_id.
    let forwarded = call(
        "forward",
        json!({
            "project_id": project_id,
            "sources": [{ "agent_id": coder }],
            "recipients": [r1],
            "text": "see this"
        }),
    )
    .await;
    let idle = call(
        "wait_agent",
        json!({ "project_id": project_id, "agent_id": r1, "timeout_seconds": 10 }),
    )
    .await;
    assert_eq!(idle["status"], "idle");
    call(
        "cancel_send",
        json!({ "project_id": project_id, "send_id": forwarded["send_id"] }),
    )
    .await;
    call(
        "stop_agent",
        json!({ "project_id": project_id, "agent_id": r2 }),
    )
    .await;

    // A run that fails, so it can be dismissed.
    env.adapter.push(Script::failing("nope"));
    let failed = call(
        "run_workflow",
        json!({ "project_id": project_id, "name": "pair", "inputs": pair_inputs(&agents) }),
    )
    .await;
    let ended = call(
        "wait_workflow",
        json!({ "project_id": project_id, "run_id": failed["run_id"], "timeout_seconds": 10 }),
    )
    .await;
    assert_eq!(ended["status"], "failed");
    // The send went out; the turn failed while the next step waited for it.
    assert_eq!(ended["label"], "Greeted", "the failed step's label");
    assert_eq!(
        ended["recipients"],
        json!([{ "agent_id": coder, "name": "coder" }]),
        "and the agent it waited on, as the engine resolved it"
    );
    assert_eq!(ended["sends"][0]["label"], "Greet");
    assert_eq!(
        ended["sends"][0]["recipients"],
        json!([{ "agent_id": coder, "name": "coder", "dispatched": true }]),
        "the send the run made, with whom it reached"
    );
    let replies = call(
        "read_workflow_run",
        json!({ "project_id": project_id, "run_id": failed["run_id"] }),
    )
    .await;
    assert_eq!(replies["status"], "failed");
    assert_eq!(
        (
            &replies["sends"][0]["label"],
            &replies["sends"][0]["recipients"][0]["name"],
            &replies["sends"][0]["recipients"][0]["status"],
        ),
        (&json!("Greet"), &json!("coder"), &json!("failed")),
        "the run's send, with its recipient's reply status"
    );
    let runs = call("list_workflow_runs", json!({ "project_id": project_id })).await;
    assert_eq!(runs.as_array().unwrap().len(), 1);
    let dismissed = call(
        "dismiss_workflow_run",
        json!({ "project_id": project_id, "run_id": failed["run_id"] }),
    )
    .await;
    assert_eq!(dismissed["status"], "failed");

    // A run held mid-step, so it can be cancelled.
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("greeting", &gate));
    let running = call(
        "run_workflow",
        json!({ "project_id": project_id, "name": "pair", "inputs": pair_inputs(&agents) }),
    )
    .await;
    await_turn_running(&env.state, coder).await;
    call(
        "cancel_workflow_run",
        json!({ "project_id": project_id, "run_id": running["run_id"] }),
    )
    .await;
    let cancelled = call(
        "wait_workflow",
        json!({ "project_id": project_id, "run_id": running["run_id"], "timeout_seconds": 10 }),
    )
    .await;
    assert_eq!(cancelled["status"], "cancelled");

    called.sort();
    called.dedup();
    let mut every: Vec<String> = ToolName::ALL
        .iter()
        .map(|t| t.as_str().to_owned())
        .collect();
    every.sort();
    assert_eq!(called, every, "every tool was called");
}

/// One client session against a fresh project, calling tools through the
/// in-process router and returning each whole result envelope.
struct Capped {
    env: TestEnv,
    project_id: ProjectId,
    coder: AgentId,
    router: axum::Router,
    _shutdown: server::Shutdown,
    /// `None` for a client on protocol 2026-07-28, which has none.
    session: Option<String>,
    id: u64,
}

impl Capped {
    async fn start() -> Self {
        Self::start_with(true).await
    }

    async fn start_sessionless() -> Self {
        Self::start_with(false).await
    }

    async fn start_with(session: bool) -> Self {
        let (env, project_id, agents) = workflow_env().await;
        let (router, shutdown) = in_process(&env);
        let session = if session {
            Some(open_session(&router).await)
        } else {
            None
        };
        Self {
            env,
            project_id,
            coder: agents[0],
            router,
            _shutdown: shutdown,
            session,
            id: 1,
        }
    }

    async fn call(&mut self, name: &str, args: Value) -> Value {
        self.call_with_token(name, args, None).await
    }

    /// [`Self::call`] with a progress token, as Claude Code and Codex send one.
    async fn call_with_progress(&mut self, name: &str, args: Value) -> Value {
        let token = format!("call-{}", self.id + 1);
        self.call_with_token(name, args, Some(&token)).await
    }

    async fn call_with_token(&mut self, name: &str, args: Value, token: Option<&str>) -> Value {
        self.id += 1;
        let (is_error, body) = match &self.session {
            Some(session) => {
                let meta = token.map(|token| json!({ "progressToken": token }));
                let request = tool_call(self.id, name, &args, meta);
                let response = post_in_process(&self.router, Some(session), &request).await;
                let (message, _) = read_sse(response, self.id).await;
                (
                    message["result"]["isError"].as_bool().unwrap_or(false),
                    tool_reply(&message),
                )
            }
            None => call_sessionless(&self.router, self.id, name, &args, token).await,
        };
        assert!(!is_error, "{name} failed: {body}");
        body
    }

    /// One send to the coder, scripted to reply with `reply`, waited to done.
    async fn exchange(&mut self, reply: &str) -> Value {
        self.env.adapter.push(Script::reply(reply));
        let (project_id, coder) = (self.project_id, self.coder);
        let sent = self
            .call(
                "send",
                json!({ "project_id": project_id, "recipients": [coder], "text": "go" }),
            )
            .await;
        let send_id = sent["result"]["send_id"].clone();
        let waited = self
            .call(
                "wait_send",
                json!({ "project_id": project_id, "send_id": send_id, "timeout_seconds": 10 }),
            )
            .await;
        assert_eq!(waited["result"]["done"], true);
        send_id
    }
}

fn serialized_len(body: &Value) -> usize {
    serde_json::to_string(body).unwrap().len()
}

/// The one cut's follow-up call, as a capped result lists it. The tool it
/// names is checked against the catalog: the name is a string in `ops`, so a
/// renamed tool would otherwise leave every cut pointing at one that is gone.
fn hint_of(body: &Value) -> Value {
    let cuts = body["truncated"].as_array().unwrap();
    assert_eq!(cuts.len(), 1, "one reply was cut: {body}");
    let hint = cuts[0]["read_with"].clone();
    let tool = hint["tool"].as_str().unwrap();
    assert!(
        ToolName::parse(tool).is_some(),
        "a cut's read_with names {tool}, which is not a tool"
    );
    hint
}

/// A hint's arguments, without the tool name it carries.
fn args_of(hint: &Value) -> Value {
    let mut args = hint.clone();
    args.as_object_mut().unwrap().remove("tool");
    args
}

/// `max_chars` keeps a conversation under the size a client can show: older
/// items go first, the newest stays whole while it fits, a value below the
/// floor is raised to it rather than refused, and a single item cut on its
/// own lists a follow-up call that keeps the cap.
#[tokio::test]
async fn max_chars_keeps_a_conversation_under_the_size_asked_for() {
    let mut t = Capped::start().await;
    for i in 0..4 {
        t.exchange(&format!("{i}-{}", "r".repeat(12_000))).await;
    }
    let project_id = t.project_id;

    let whole = t
        .call_with_progress("read_conversation", json!({ "project_id": project_id }))
        .await;
    assert_eq!(
        whole["items_omitted"], 0,
        "four exchanges fit the full budget, a client with a progress token's default"
    );
    let no_token = t
        .call("read_conversation", json!({ "project_id": project_id }))
        .await;
    assert!(
        serialized_len(&no_token) <= 45_000,
        "a client that sends no progress token (Claude Desktop through mcp-remote) gets results it shows inline"
    );
    assert!(no_token["items_omitted"].as_u64().unwrap() > 0);

    let capped = t
        .call(
            "read_conversation",
            json!({ "project_id": project_id, "max_chars": 20_000 }),
        )
        .await;
    assert!(serialized_len(&capped) <= 20_000);
    assert!(capped["items_omitted"].as_u64().unwrap() > 0);
    let items = capped["result"]["items"].as_array().unwrap();
    assert!(
        items.last().unwrap()["text"]
            .as_str()
            .unwrap()
            .starts_with("3-"),
        "the newest reply is kept whole"
    );

    let floored = t
        .call(
            "read_conversation",
            json!({ "project_id": project_id, "max_chars": 5 }),
        )
        .await;
    assert!(serialized_len(&floored) <= 10_000);

    let newest_only = t
        .call(
            "read_conversation",
            json!({ "project_id": project_id, "last_n_items": 1, "max_chars": 10_000 }),
        )
        .await;
    assert!(serialized_len(&newest_only) <= 10_000);
    assert_eq!(hint_of(&newest_only)["max_chars"], 10_000);
}

/// A reply cut to a caller's cap lists a follow-up call that keeps the cap,
/// so following it stays under the size asked for; a page shrinks under the
/// cap too; and the agent's latest answer, read or waited for, is cut the
/// same way.
#[tokio::test]
async fn a_capped_reply_lists_a_follow_up_call_that_keeps_the_cap() {
    let mut t = Capped::start().await;
    // Long enough that following the capped result's hint still leaves text.
    let send_id = t.exchange(&format!("4-{}", "r".repeat(30_000))).await;
    let (project_id, coder) = (t.project_id, t.coder);

    let waited = t
        .call(
            "wait_send",
            json!({ "project_id": project_id, "send_id": send_id, "max_chars": 10_000 }),
        )
        .await;
    assert!(serialized_len(&waited) <= 10_000);
    let hint = hint_of(&waited);
    assert_eq!(hint["max_chars"], 10_000, "the follow-up keeps the cap");
    let rest = t.call("read_reply", args_of(&hint)).await;
    assert!(serialized_len(&rest) <= 10_000);
    assert_eq!(rest["result"]["offset"], hint["offset"]);
    assert!(
        rest["result"]["next_offset"].is_number(),
        "more remains after one capped page"
    );

    let page = t
        .call(
            "read_reply",
            json!({ "project_id": project_id, "send_id": send_id, "agent_id": coder, "max_chars": 12_000 }),
        )
        .await;
    assert_eq!(page["result"]["text"].as_str().unwrap().len(), 7_000);
    assert_eq!(page["result"]["next_offset"], 7_000);

    let output = t
        .call(
            "read_latest_reply",
            json!({ "project_id": project_id, "agent_id": coder, "max_chars": 10_000 }),
        )
        .await;
    assert!(serialized_len(&output) <= 10_000);
    assert_eq!(hint_of(&output)["max_chars"], 10_000);

    let idle = t
        .call(
            "wait_agent",
            json!({ "project_id": project_id, "agent_id": coder, "max_chars": 10_000 }),
        )
        .await;
    assert_eq!(idle["result"]["status"], "idle");
    assert!(serialized_len(&idle) <= 10_000);
    assert_eq!(hint_of(&idle)["max_chars"], 10_000);
    assert!(
        idle["result"]["activity"].is_null(),
        "an idle agent has no running turn to report: {}",
        idle["result"]
    );

    let agents = t
        .call("list_agents", json!({ "project_id": project_id }))
        .await;
    let listed = agents["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == json!(coder))
        .unwrap();
    assert!(listed["activity"].is_null(), "{listed}");

    let cancelled = t
        .call(
            "cancel_send",
            json!({ "project_id": project_id, "send_id": send_id }),
        )
        .await;
    assert_eq!(cancelled["result"]["outcome"], "already_finished");
    assert_eq!(cancelled["result"]["recipients"], json!([]));
}

/// A running turn reports its activity in the agent list and in its send's
/// wait; once it ends, the agent reports none.
#[tokio::test]
async fn a_running_turn_reports_its_activity_and_an_idle_agent_none() {
    let mut t = Capped::start().await;
    let gate = Arc::new(Notify::new());
    t.env.adapter.push(Script::parked("partial", &gate));
    let (project_id, coder) = (t.project_id, t.coder);
    let sent = t
        .call(
            "send",
            json!({ "project_id": project_id, "recipients": [coder], "text": "go" }),
        )
        .await;
    let send_id: SendId = serde_json::from_value(sent["result"]["send_id"].clone()).unwrap();
    // Wait on the ledger's own record of the turn's start, which is what
    // activity reads, rather than on the dispatcher, which can see it first.
    let mut started = false;
    for _ in 0..500 {
        if t.env
            .state
            .ledger
            .send(send_id)
            .is_some_and(|s| s.recipients[0].status == SendStatus::Running)
        {
            started = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(started, "the turn never started");

    let running_agent = |agents: &Value| {
        agents["result"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == json!(coder))
            .unwrap()
            .clone()
    };
    let agents = t
        .call("list_agents", json!({ "project_id": project_id }))
        .await;
    let listed = running_agent(&agents);
    assert!(
        listed["activity"]["seconds_since_output"].is_u64(),
        "{listed}"
    );
    let waiting = t
        .call(
            "wait_send",
            json!({ "project_id": project_id, "send_id": send_id, "timeout_seconds": 1 }),
        )
        .await;
    assert_eq!(waiting["result"]["done"], false);
    assert!(
        waiting["result"]["recipients"][0]["activity"].is_object(),
        "{waiting}"
    );

    gate.notify_one();
    let done = t
        .call(
            "wait_send",
            json!({ "project_id": project_id, "send_id": send_id, "timeout_seconds": 10 }),
        )
        .await;
    assert_eq!(done["result"]["done"], true);
    assert!(done["result"]["recipients"][0]["activity"].is_null());
    let agents = t
        .call("list_agents", json!({ "project_id": project_id }))
        .await;
    assert!(running_agent(&agents)["activity"].is_null());
}

/// A finished reply carries the agent's context after the turn, wherever the
/// orchestrator reads it: the send's wait, the agent's latest answer, and
/// the wait for the agent.
#[tokio::test]
async fn a_finished_reply_carries_the_agents_context() {
    let mut t = Capped::start().await;
    t.env
        .adapter
        .push(Script::reply("done").with_context(150_000, 200_000));
    let (project_id, coder) = (t.project_id, t.coder);
    t.env.put_on_sonnet_auto(coder);
    // Every field, so one that was renamed cannot stay beside its new name.
    let context = json!({
        "used_tokens": 150_000,
        "window_tokens": 200_000,
        "window_fraction": 0.75,
        "compaction_limit_tokens": 400_000,
        "compaction_limit_fraction": 0.375,
    });
    let sent = t
        .call(
            "send",
            json!({ "project_id": project_id, "recipients": [coder], "text": "go" }),
        )
        .await;
    let done = t
        .call(
            "wait_send",
            json!({ "project_id": project_id, "send_id": sent["result"]["send_id"], "timeout_seconds": 10 }),
        )
        .await;
    assert_eq!(done["result"]["done"], true);
    assert_eq!(
        done["result"]["recipients"][0]["context"], context,
        "{done}"
    );

    let latest = t
        .call(
            "read_latest_reply",
            json!({ "project_id": project_id, "agent_id": coder }),
        )
        .await;
    assert_eq!(latest["result"]["context"], context);
    let idle = t
        .call(
            "wait_agent",
            json!({ "project_id": project_id, "agent_id": coder }),
        )
        .await;
    assert_eq!(idle["result"]["output"]["context"], context);
    let agents = t
        .call("list_agents", json!({ "project_id": project_id }))
        .await;
    let listed = agents["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| uuid(&agent["id"]) == coder)
        .unwrap();
    assert_eq!(listed["context"], context);
}

#[tokio::test]
async fn a_conversation_over_its_limit_reports_a_share_above_1_and_one_with_no_window_reports_none()
{
    let mut t = Capped::start().await;
    t.env.adapter.push(Script::reply("done"));
    let (project_id, coder) = (t.project_id, t.coder);
    t.env.put_on_sonnet_auto(coder);
    let sent = t
        .call(
            "send",
            json!({ "project_id": project_id, "recipients": [coder], "text": "go" }),
        )
        .await;
    let wait = json!({ "project_id": project_id, "send_id": sent["result"]["send_id"], "timeout_seconds": 10 });
    let latest = json!({ "project_id": project_id, "agent_id": coder });
    assert_eq!(
        t.call("wait_send", wait.clone()).await["result"]["done"],
        true
    );

    let mut usage = crate::ops::test_support::turn_usage(450_000, Some(1_000_000));
    t.env
        .state
        .context
        .note_live(coder, chrono::Utc::now(), &usage);
    let waited = t.call("wait_send", wait.clone()).await;
    let read = t.call("read_latest_reply", latest.clone()).await;
    for context in [
        &waited["result"]["recipients"][0]["context"],
        &read["result"]["context"],
    ] {
        assert_eq!(context["compaction_limit_fraction"], 1.125, "{context}");
        assert_eq!(context["window_fraction"], 0.45, "{context}");
    }

    usage.context_window = None;
    t.env
        .state
        .context
        .note_live(coder, chrono::Utc::now(), &usage);
    let waited = t.call("wait_send", wait).await;
    let read = t.call("read_latest_reply", latest).await;
    for carrier in [&waited["result"]["recipients"][0], &read["result"]] {
        assert_eq!(carrier["status"], "completed", "{carrier}");
        assert!(carrier.get("context").is_none(), "{carrier}");
    }
}

const TWICE_WORKFLOW: &str = "name: twice
description: test
inputs:
  coder:
    type: agent
steps:
  - label: First
    send:
      to: \"{{- coder -}}\"
      text: one
  - label: First answer
    wait_for:
      agent: \"{{ coder }}\"
  - label: Second
    send:
      to: \"{{ coder }}\"
      text: two
  - label: Second answer
    wait_for:
      agent: \"{{ coder }}\"
";

/// A run lists every send it made, with the agents the engine resolved (a
/// whitespace-trimmed target included), so an agent's first answer stays
/// readable by its send id after the agent has answered a later step.
#[tokio::test]
async fn a_workflow_lists_each_send_so_an_earlier_reply_stays_readable() {
    let mut t = Capped::start().await;
    std::fs::write(t.env.workflows_dir().join("twice.yaml"), TWICE_WORKFLOW).unwrap();
    t.env.adapter.push(Script::reply("first answer"));
    t.env.adapter.push(Script::reply("second answer"));
    let (project_id, coder) = (t.project_id, t.coder);

    let started = t
        .call(
            "run_workflow",
            json!({ "project_id": project_id, "name": "twice", "inputs": { "coder": coder } }),
        )
        .await;
    let run_id = started["result"]["run_id"].clone();
    let ended = t
        .call(
            "wait_workflow",
            json!({ "project_id": project_id, "run_id": run_id, "timeout_seconds": 10 }),
        )
        .await;
    assert_eq!(ended["result"]["status"], "completed", "{ended}");
    let sends = ended["result"]["sends"].as_array().unwrap();
    assert_eq!(sends.len(), 2, "{ended}");
    assert_eq!(sends[0]["step"], 0);
    assert_eq!(
        sends[0]["recipients"],
        json!([{ "agent_id": coder, "name": "coder", "dispatched": true }]),
        "a trimmed target resolves to the agent, not to its template text"
    );
    assert_eq!(sends[1]["step"], 2);

    let first = t
        .call(
            "read_reply",
            json!({ "project_id": project_id, "send_id": sends[0]["send_id"], "agent_id": coder }),
        )
        .await;
    assert_eq!(first["result"]["text"], "first answer");
    let latest = t
        .call(
            "read_latest_reply",
            json!({ "project_id": project_id, "agent_id": coder }),
        )
        .await;
    assert_eq!(
        latest["result"]["text"], "second answer",
        "the latest answer alone cannot reach the first"
    );
}

// --- several orchestrators at once ---------------------------------------------------

/// Each project's conversation holds its own message and none of the other's,
/// and its replies come from its own agents.
async fn assert_conversation_is_its_own(
    client: &RunningService<RoleClient, Recorder>,
    project_id: ProjectId,
    own_agents: &[AgentId],
    own_text: &str,
    other_text: &str,
) {
    let conversation = ok(
        client,
        "read_conversation",
        json!({ "project_id": project_id }),
    )
    .await;
    let items = conversation["items"].as_array().unwrap();
    let texts: Vec<&str> = items
        .iter()
        .filter(|i| i["kind"] == "user_message")
        .filter_map(|i| i["text"].as_str())
        .collect();
    assert!(texts.iter().any(|t| t.contains(own_text)), "{texts:?}");
    assert!(!texts.iter().any(|t| t.contains(other_text)), "{texts:?}");
    for turn in items.iter().filter(|i| i["kind"] == "agent_turn") {
        assert!(
            own_agents.contains(&uuid(&turn["agent_id"])),
            "a reply from another project's agent: {turn}"
        );
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Two orchestrators through one shared timeline; linear.
async fn two_orchestrators_work_in_two_projects_at_the_same_time() {
    let (mut env, alpha, alpha_agents) = workflow_env().await;
    let beta = env.project("beta");
    let beta_agents: Vec<AgentId> = ["coder", "r1", "r2"]
        .iter()
        .map(|n| env.agent(beta, n))
        .collect();
    let (listener, url) = serve(&env).await;
    let (one, two) = (connect(&url, TOKEN).await, connect(&url, TOKEN).await);

    // Each project's first turn is held open, so both are running at once.
    let (gate_a, gate_b) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    env.adapter.push(Script::parked("working", &gate_a));
    env.adapter.push(Script::parked("working", &gate_b));
    let alpha_send = ok(
        &one,
        "send",
        json!({ "project_id": alpha, "recipients": [alpha_agents[0]], "text": "alpha task" }),
    )
    .await;
    await_turn_running(&env.state, alpha_agents[0]).await;
    let beta_send = ok(
        &two,
        "send",
        json!({ "project_id": beta, "recipients": [beta_agents[0]], "text": "beta task" }),
    )
    .await;
    await_turn_running(&env.state, beta_agents[0]).await;
    let ids = [uuid(&alpha_send["send_id"]), uuid(&beta_send["send_id"])];
    for id in ids {
        assert_eq!(
            env.state.ledger.send(id).unwrap().recipients[0].status,
            SendStatus::Running,
            "both projects' turns run at once"
        );
    }

    gate_a.notify_one();
    gate_b.notify_one();
    let (alpha_done, beta_done) = tokio::join!(
        ok(
            &one,
            "wait_send",
            json!({ "project_id": alpha, "send_id": ids[0], "timeout_seconds": 10 }),
        ),
        ok(
            &two,
            "wait_send",
            json!({ "project_id": beta, "send_id": ids[1], "timeout_seconds": 10 }),
        ),
    );
    for done in [&alpha_done, &beta_done] {
        assert_eq!(done["done"], true, "{done}");
        assert_eq!(done["recipients"][0]["status"], "completed");
    }
    assert_conversation_is_its_own(&one, alpha, &alpha_agents, "alpha task", "beta task").await;
    assert_conversation_is_its_own(&two, beta, &beta_agents, "beta task", "alpha task").await;

    // Each project runs a workflow while the other's is running.
    let (gate_c, gate_d) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    env.adapter.push(Script::parked("greeting", &gate_c));
    env.adapter.push(Script::parked("greeting", &gate_d));
    let alpha_run = ok(
        &one,
        "run_workflow",
        json!({ "project_id": alpha, "name": "pair", "inputs": pair_inputs(&alpha_agents) }),
    )
    .await;
    await_turn_running(&env.state, alpha_agents[0]).await;
    let beta_run = ok(
        &two,
        "run_workflow",
        json!({ "project_id": beta, "name": "pair", "inputs": pair_inputs(&beta_agents) }),
    )
    .await;
    await_turn_running(&env.state, beta_agents[0]).await;
    for (client, project_id) in [(&one, alpha), (&two, beta)] {
        let runs = ok(
            client,
            "list_workflow_runs",
            json!({ "project_id": project_id }),
        )
        .await;
        assert_eq!(runs.as_array().unwrap().len(), 1, "{runs}");
        assert_eq!(runs[0]["status"], "running");
    }

    gate_c.notify_one();
    gate_d.notify_one();
    let (alpha_ended, beta_ended) = tokio::join!(
        ok(
            &one,
            "wait_workflow",
            json!({ "project_id": alpha, "run_id": alpha_run["run_id"], "timeout_seconds": 10 }),
        ),
        ok(
            &two,
            "wait_workflow",
            json!({ "project_id": beta, "run_id": beta_run["run_id"], "timeout_seconds": 10 }),
        ),
    );
    assert_eq!(alpha_ended["status"], "completed", "{alpha_ended}");
    assert_eq!(beta_ended["status"], "completed", "{beta_ended}");

    one.cancel().await.unwrap();
    two.cancel().await.unwrap();
    listener.stop().await;
}

// --- live: real clients ---------------------------------------------------------------
//
// These drive the server from the real Claude Code and Codex CLIs, so a client
// update that changes how it calls the server is noticed. Switchboard's own
// agents stay scripted: only the orchestrating client is real, and each test
// costs one small orchestrator session.

/// The smallest real loop: find ids, send, wait, read the reply.
const LIVE_PROMPT: &str = "Use the switchboard MCP tools. Find the project named p and its \
agent named worker. Send worker the message hello, wait until that send is done, then reply \
with exactly the text worker answered and nothing else.";

/// What the scripted worker answers `hello` with.
const LIVE_REPLY: &str = "ack: hello";

/// How a client run ended.
#[derive(Debug)]
enum ClientRun {
    Succeeded(String),
    Failed {
        status: std::process::ExitStatus,
        stdout: String,
        stderr: String,
    },
    TimedOut {
        stdout: String,
        stderr: String,
    },
}

/// Run `command` to completion within five minutes and return its stdout, or
/// fail the test showing the end of what the client printed, so a client
/// change that breaks the loop says how.
async fn run_client(command: &mut tokio::process::Command) -> String {
    let tail = |text: &str| {
        let start = text.len().saturating_sub(4_000);
        text.get(start..).unwrap_or(text).to_owned()
    };
    match run_client_within(command, Duration::from_mins(5), Duration::from_secs(2)).await {
        ClientRun::Succeeded(stdout) => stdout,
        ClientRun::Failed {
            status,
            stdout,
            stderr,
        } => panic!(
            "the client failed ({status}):\n{}\n{}",
            tail(&stdout),
            tail(&stderr)
        ),
        ClientRun::TimedOut { stdout, stderr } => panic!(
            "the client did not finish within five minutes:\n{}\n{}",
            tail(&stdout),
            tail(&stderr)
        ),
    }
}

/// How long the client's output may take to close once it has been stopped.
const OUTPUT_DRAIN_LIMIT: Duration = Duration::from_secs(10);

/// Run `command` within `limit`, and leave nothing of it running however it
/// ends. The client runs in its own process group, recorded when it starts
/// (its id cannot be looked up once it has exited), because a client's
/// launcher can start workers that outlive it and hold its output open:
/// Codex's does. A timed-out group is asked to stop, given `grace`, then
/// killed; the group is killed however the run ends, a panic included, which
/// is a no-op when nothing of it remains. Reading its output is time-limited
/// too, and whatever was read is kept for the report.
async fn run_client_within(
    command: &mut tokio::process::Command,
    limit: Duration,
    grace: Duration,
) -> ClientRun {
    let mut child = command
        // Empty input: `codex exec` otherwise waits for more of the prompt on
        // an open stdin.
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("the client could be started");
    let group = child.id();
    let killer = GroupKiller(group);
    let (stdout, mut stdout_task) = collect_output(child.stdout.take().unwrap());
    let (stderr, mut stderr_task) = collect_output(child.stderr.take().unwrap());

    let status = match tokio::time::timeout(limit, child.wait()).await {
        Ok(status) => Some(status.expect("the client could be waited on")),
        Err(_elapsed) => {
            signal_group(group, "TERM");
            let _ = tokio::time::timeout(grace, child.wait()).await;
            None
        }
    };
    drop(killer);
    let _ = child.kill().await;

    let drained = tokio::time::timeout(OUTPUT_DRAIN_LIMIT, async {
        let _ = (&mut stdout_task).await;
        let _ = (&mut stderr_task).await;
    })
    .await;
    if drained.is_err() {
        stdout_task.abort();
        stderr_task.abort();
        let _ = stdout_task.await;
        let _ = stderr_task.await;
    }
    let text = |buffer: &Arc<Mutex<Vec<u8>>>| {
        String::from_utf8_lossy(&buffer.lock().unwrap()).into_owned()
    };
    let (stdout, stderr) = (text(&stdout), text(&stderr));
    match status {
        Some(status) if status.success() => ClientRun::Succeeded(stdout),
        Some(status) => ClientRun::Failed {
            status,
            stdout,
            stderr,
        },
        None => ClientRun::TimedOut { stdout, stderr },
    }
}

/// Read `pipe` to its end in a task, into a buffer that keeps what was read
/// even if the task is stopped first.
fn collect_output(
    mut pipe: impl tokio::io::AsyncRead + Unpin + Send + 'static,
) -> (Arc<Mutex<Vec<u8>>>, tokio::task::JoinHandle<()>) {
    use tokio::io::AsyncReadExt as _;
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&buffer);
    let task = tokio::spawn(async move {
        let mut chunk = [0u8; 8_192];
        while let Ok(read) = pipe.read(&mut chunk).await {
            if read == 0 {
                break;
            }
            sink.lock().unwrap().extend_from_slice(&chunk[..read]);
        }
    });
    (buffer, task)
}

/// Send `signal` to the process group `group` leads. A group with nothing
/// left in it is not an error.
fn signal_group(group: Option<u32>, signal: &str) {
    if let Some(group) = group {
        let _ = std::process::Command::new("kill")
            .args([format!("-{signal}"), format!("-{group}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Whether process `pid` still exists, waiting a few seconds for one that
/// was just killed to be reaped.
fn process_ends(pid: &str) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        let alive = std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !alive {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[tokio::test]
async fn a_client_that_exits_leaving_a_worker_holding_its_output_is_cleaned_up() {
    // The launcher prints its worker's pid and exits at once; the worker
    // keeps the output open.
    let outcome = run_client_within(
        tokio::process::Command::new("sh").args(["-c", "sleep 600 & echo $!; exit 0"]),
        Duration::from_mins(1),
        Duration::from_millis(100),
    )
    .await;
    let ClientRun::Succeeded(stdout) = outcome else {
        panic!("the launcher's own exit was reported: {outcome:?}");
    };
    assert!(process_ends(stdout.trim()), "the worker was stopped");
}

#[tokio::test]
async fn a_client_that_ignores_the_polite_stop_is_killed_at_the_limit() {
    // Ignored signals are inherited, so the `sleep` ignores SIGTERM too.
    let outcome = run_client_within(
        tokio::process::Command::new("sh").args(["-c", "trap '' TERM; echo $$; sleep 600"]),
        Duration::from_secs(1),
        Duration::from_millis(100),
    )
    .await;
    let ClientRun::TimedOut { stdout, .. } = outcome else {
        panic!("the run was not reported as timed out: {outcome:?}");
    };
    assert!(process_ends(stdout.trim()), "the client was killed");
}

/// The worker received the message the client sent.
fn assert_worker_was_sent_hello(env: &TestEnv) {
    let prompts = crate::state::lock(&env.adapter.prompts).clone();
    assert!(
        prompts.iter().any(|p| p.contains("hello")),
        "the worker was sent hello: {prompts:?}"
    );
}

#[tokio::test]
#[ignore = "requires claude auth login — run with: make test-live"]
async fn live_claude_mcp_send_and_wait() {
    let (env, _project_id, _agent_id) = unopened_project(TestEnv::new());
    let (listener, url) = serve(&env).await;
    let folder = tempfile::TempDir::new().unwrap();
    let config = folder.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({ "mcpServers": { "switchboard": {
            "type": "http",
            "url": url,
            "headers": { "Authorization": format!("Bearer {TOKEN}") }
        } } })
        .to_string(),
    )
    .unwrap();

    let stdout = run_client(
        tokio::process::Command::new("claude")
            .current_dir(folder.path())
            .args(["-p", "--model", "haiku", "--output-format", "json"])
            .arg("--mcp-config")
            .arg(&config)
            // One `=` form: `--allowedTools` takes several values and would
            // otherwise read the prompt as another tool name.
            .args(["--strict-mcp-config", "--allowedTools=mcp__switchboard"])
            .arg(LIVE_PROMPT),
    )
    .await;

    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert!(
        result["result"]
            .as_str()
            .is_some_and(|r| r.contains(LIVE_REPLY)),
        "Claude Code answered with the worker's reply: {stdout}"
    );
    assert_worker_was_sent_hello(&env);
    listener.stop().await;
}

#[tokio::test]
#[ignore = "requires codex login — run with: make test-live"]
async fn live_codex_mcp_send_and_wait() {
    let (env, _project_id, _agent_id) = unopened_project(TestEnv::new());
    let (listener, url) = serve(&env).await;
    // A trusted folder's `.codex/config.toml` stands in for the documented
    // entry in `~/.codex/config.toml`, so the test leaves the user's file alone.
    let folder = tempfile::TempDir::new().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(git.success());
    std::fs::create_dir(root.join(".codex")).unwrap();
    std::fs::write(
        root.join(".codex/config.toml"),
        format!(
            "[mcp_servers.switchboard]\nurl = \"{url}\"\nbearer_token_env_var = \"SWITCHBOARD_TOKEN\"\ndefault_tools_approval_mode = \"approve\"\n"
        ),
    )
    .unwrap();
    let last_message = root.join("last-message.txt");

    run_client(
        tokio::process::Command::new("codex")
            .current_dir(&root)
            .env("SWITCHBOARD_TOKEN", TOKEN)
            // Trust is set as the whole `projects` table, which is how it
            // took effect when the clients were measured; a dotted key
            // naming one folder's trust did not load the folder's config.
            // Without the user's `config.toml`, so the user's own MCP
            // servers stay off.
            .args(["exec", "--ignore-user-config", "--json", "-c"])
            .arg(format!(
                "projects={{\"{}\"={{trust_level=\"trusted\"}}}}",
                root.display()
            ))
            .args(["-c", "model_reasoning_effort=\"low\""])
            .arg("--output-last-message")
            .arg(&last_message)
            .arg(LIVE_PROMPT),
    )
    .await;

    let answer = std::fs::read_to_string(&last_message).unwrap();
    assert!(
        answer.contains(LIVE_REPLY),
        "Codex answered with the worker's reply: {answer}"
    );
    assert_worker_was_sent_hello(&env);
    listener.stop().await;
}

/// The conversation shows the compaction marker, and `list_agents` reports
/// the compacted size recorded by the harness.
async fn live_compact_through_the_server(harness: switchboard_core::HarnessKind) {
    let mut env = TestEnv::live();
    let project_id = env.project("p");
    let agent_id = crate::commands::create_agent_in_project_impl(
        &env.state,
        project_id,
        "worker",
        harness,
        switchboard_core::AgentSelection::default(),
    )
    .unwrap()
    .id;
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let mut call = in_process_caller(&router, &session);
    for text in [
        "Reply with only the word ack.",
        "Reply with only the word ok.",
    ] {
        let receipt = call(
            "send",
            json!({ "project_id": project_id, "recipients": [agent_id], "text": text }),
        )
        .await;
        let waited = live_wait_for_send(
            &mut call,
            project_id,
            &receipt["send_id"],
            Duration::from_mins(3),
        )
        .await;
        assert_eq!(waited["recipients"][0]["status"], "completed", "{waited}");
    }

    let compacted = call(
        "compact_agent",
        json!({ "project_id": project_id, "agent_id": agent_id }),
    )
    .await;
    let waited = live_wait_for_send(
        &mut call,
        project_id,
        &compacted["send_id"],
        Duration::from_mins(5),
    )
    .await;
    assert_eq!(waited["recipients"][0]["status"], "completed", "{waited}");

    let conversation = call("read_conversation", json!({ "project_id": project_id })).await;
    assert!(
        conversation["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "compacted" && uuid(&item["agent_id"]) == agent_id),
        "the conversation shows the compaction marker: {conversation}"
    );
    let project = crate::ops::read::project_readonly(&env.state, project_id).unwrap();
    let record = project
        .list_agents()
        .unwrap()
        .into_iter()
        .find(|a| a.id == agent_id)
        .unwrap();
    let transcript =
        crate::commands::load_agent_transcript(&project, &record, &env.home()).unwrap();
    let marker_figure = transcript
        .turns
        .iter()
        .filter_map(|turn| match turn {
            switchboard_harness::Turn::System {
                marker:
                    switchboard_harness::SystemMarker::Compaction {
                        context_after: Some(context),
                        ..
                    },
                ..
            } => Some(context.tokens),
            _ => None,
        })
        .next_back()
        .expect("the session file records the compacted size");
    let agents = call("list_agents", json!({ "project_id": project_id })).await;
    let listed = agents
        .as_array()
        .unwrap()
        .iter()
        .find(|a| uuid(&a["id"]) == agent_id)
        .unwrap();
    assert_eq!(
        listed["context"]["used_tokens"],
        json!(marker_figure),
        "list_agents reports the marker's figure: {listed}"
    );
}

#[test]
fn a_forks_answer_after_a_stop_fits_inside_the_servers_grace() {
    // The fork call waits this long for its task after a stop; the server
    // waits CALLS_GRACE for the call. The answer reaches the client only
    // while the first is shorter.
    assert!(crate::ops::fork::STOP_ANSWER_ALLOWANCE < server::CALLS_GRACE);
}

/// A fork through the server with a real agent: a two-message source of
/// one-word replies, a fork sent one more, and the fork's conversation holds
/// the source's turns and the reply while the source's is unchanged.
async fn live_fork_through_the_server(harness: switchboard_core::HarnessKind) {
    let mut env = TestEnv::live();
    let project_id = env.project("p");
    let source = crate::commands::create_agent_in_project_impl(
        &env.state,
        project_id,
        "worker",
        harness,
        switchboard_core::AgentSelection::default(),
    )
    .unwrap()
    .id;
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let mut call = in_process_caller(&router, &session);
    for text in [
        "Reply with only the word ack.",
        "Reply with only the word ok.",
    ] {
        let receipt = call(
            "send",
            json!({ "project_id": project_id, "recipients": [source], "text": text }),
        )
        .await;
        let waited = live_wait_for_send(
            &mut call,
            project_id,
            &receipt["send_id"],
            Duration::from_mins(3),
        )
        .await;
        assert_eq!(waited["recipients"][0]["status"], "completed", "{waited}");
    }
    let turns_of = |conversation: &Value, agent: uuid::Uuid| -> Vec<String> {
        conversation["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["kind"] == "agent_turn" && uuid(&item["agent_id"]) == agent)
            .map(|item| item["text"].as_str().unwrap_or_default().trim().to_owned())
            .collect()
    };
    let before = call("read_conversation", json!({ "project_id": project_id })).await;
    let source_turns = turns_of(&before, source);
    assert_eq!(source_turns.len(), 2, "{before}");
    // `fork_agent` refuses a source with a running turn. After the reply, it
    // waits for the source's session to be released.
    live_wait_until(
        &mut call,
        "wait_agent",
        json!({ "project_id": project_id, "agent_id": source }),
        Duration::from_mins(1),
        |reply| reply["status"] == "idle",
    )
    .await;

    let forked = call(
        "fork_agent",
        json!({ "project_id": project_id, "agent_id": source, "text": "Reply with only the word ack." }),
    )
    .await;
    let fork_id = uuid(&forked["fork"]["id"]);
    assert_eq!(forked["fork"]["name"], "worker-fork", "{forked}");
    let waited = live_wait_for_send(
        &mut call,
        project_id,
        &forked["send_id"],
        Duration::from_mins(5),
    )
    .await;
    assert_eq!(waited["recipients"][0]["status"], "completed", "{waited}");

    let after = call("read_conversation", json!({ "project_id": project_id })).await;
    let fork_turns = turns_of(&after, fork_id);
    assert_eq!(
        fork_turns.len(),
        3,
        "the fork holds the source's two turns and its reply: {after}"
    );
    assert_eq!(&fork_turns[..2], &source_turns[..], "{after}");
    assert!(
        fork_turns[2].to_lowercase().contains("ack"),
        "the fork replied: {after}"
    );
    assert_eq!(
        turns_of(&after, source),
        source_turns,
        "the source is unchanged"
    );
}

/// A named pipe an agent's `cat` blocks on until the test releases it, so the
/// test decides when the agent's turn can end. Dropping it frees a `cat` still
/// waiting on the pipe, as after a cancelled turn or a failed assertion.
struct PipeGate {
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl PipeGate {
    fn new() -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("gate");
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success(), "mkfifo failed: {made}");
        Self { path, _dir: dir }
    }

    fn prompt(&self) -> String {
        format!(
            "Run the shell command `cat {}` with your Bash tool. When it finishes, reply with \
             only the word done.",
            self.path.display()
        )
    }

    /// Write one line to the pipe, which ends the agent's `cat`. The writer
    /// blocks until a reader opens the pipe, so it is killed at the deadline
    /// and the test fails instead of hanging.
    async fn release(&self) {
        let mut writer = tokio::process::Command::new("sh")
            .args(["-c", "echo go > \"$1\"", "sh"])
            .arg(&self.path)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let Ok(status) = tokio::time::timeout(Duration::from_mins(1), writer.wait()).await else {
            writer.kill().await.unwrap();
            panic!("the agent's cat did not open the pipe within a minute");
        };
        assert!(status.unwrap().success(), "the release write failed");
    }
}

impl Drop for PipeGate {
    fn drop(&mut self) {
        // Opening a pipe for both reading and writing never blocks, and it
        // gives a `cat` waiting for a writer its end of input.
        let _ = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path);
    }
}

/// Poll `wait_send` until the send's only recipient is running with a Bash
/// call open and has run at least two seconds, and return that result. The two
/// seconds catch a `started_at` stamped at the look instead of at the turn's
/// start, which a span of zero would match. Fails, showing the last result, if
/// the turn ends first or never gets there.
async fn live_running_in_bash(
    client: &RunningService<RoleClient, Recorder>,
    project_id: ProjectId,
    send_id: &Value,
) -> Value {
    let mut reply = Value::Null;
    for _ in 0..120 {
        reply = ok(
            client,
            "wait_send",
            json!({ "project_id": project_id, "send_id": send_id, "timeout_seconds": 1 }),
        )
        .await;
        assert_ne!(
            reply["done"], true,
            "the turn ended before its Bash call was seen: {reply}"
        );
        let recipient = &reply["recipients"][0];
        let in_bash = recipient["activity"]["open_tool_calls"]
            .as_array()
            .is_some_and(|calls| calls.iter().any(|call| call["name"] == "Bash"));
        let ran = recipient["running_seconds"]
            .as_u64()
            .is_some_and(|seconds| seconds >= 2);
        if recipient["status"] == "running" && in_bash && ran {
            return reply;
        }
    }
    panic!("the turn never ran two seconds with a Bash call open: {reply}");
}

/// Repeat each bounded tool call until the result is ready or the total wait expires.
async fn live_wait_until(
    call: &mut impl AsyncFnMut(&str, Value) -> Value,
    tool: &str,
    mut args: Value,
    limit: Duration,
    ready: impl Fn(&Value) -> bool,
) -> Value {
    args["timeout_seconds"] = json!(30);
    let mut reply = Value::Null;
    tokio::time::timeout(limit, async {
        loop {
            reply = call(tool, args.clone()).await;
            if ready(&reply) {
                break;
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("{tool} timed out after {limit:?} for {args}. Last result: {reply}")
    });
    reply
}

async fn live_wait_for_send(
    call: &mut impl AsyncFnMut(&str, Value) -> Value,
    project_id: ProjectId,
    send_id: &Value,
    limit: Duration,
) -> Value {
    live_wait_until(
        call,
        "wait_send",
        json!({ "project_id": project_id, "send_id": send_id }),
        limit,
        |reply| reply["done"] == true,
    )
    .await
}

async fn live_done(
    client: &RunningService<RoleClient, Recorder>,
    project_id: ProjectId,
    send_id: &Value,
) -> Value {
    let mut call = async |tool: &str, args: Value| ok(client, tool, args).await;
    live_wait_for_send(&mut call, project_id, send_id, Duration::from_mins(10)).await
}

#[tokio::test(start_paused = true)]
async fn a_live_send_wait_retries_after_an_unfinished_reply() {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("ack", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let mut call = in_process_caller(&router, &session);
    let send_id = json!(send_id);
    let release = async {
        tokio::time::sleep(Duration::from_mins(1)).await;
        gate.notify_one();
    };
    let (waited, ()) = tokio::join!(
        live_wait_for_send(&mut call, project_id, &send_id, Duration::from_mins(3)),
        release,
    );
    assert_eq!(waited["recipients"][0]["status"], "completed", "{waited}");
}

/// Check every span the result's only recipient carries, and every span it
/// leaves out, against the timestamps in the same result.
fn assert_spans(result: &Value) {
    let now = instant(&result["now"]);
    let recipient = &result["recipients"][0];
    let started = recipient.get("started_at").map(instant);
    let ended = recipient.get("ended_at").map(instant);
    let running = recipient["status"] == "running";
    let expected = [
        (
            "running_seconds",
            started
                .filter(|_| running)
                .map(|started| whole_seconds(started, now)),
        ),
        (
            "duration_seconds",
            started
                .zip(ended)
                .map(|(started, ended)| whole_seconds(started, ended)),
        ),
        (
            "seconds_since_ended",
            ended.map(|ended| whole_seconds(ended, now)),
        ),
    ];
    for (field, span) in expected {
        match span {
            Some(seconds) => assert_eq!(
                recipient.get(field),
                Some(&json!(seconds)),
                "{field}: {result}"
            ),
            None => assert!(
                recipient.get(field).is_none(),
                "{field} is left out: {result}"
            ),
        }
    }
}

/// A real Claude agent's turn times through the server: a running turn, the
/// same turn completed, a turn cancelled while it ran, and both ended turns
/// again from the journal after a restart. The agent blocks on a pipe with its
/// Bash tool, so each turn runs until the test releases or cancels it. Prints
/// each result, for a person to read the real shape.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
#[allow(clippy::too_many_lines)] // One agent's turns, live and then from the journal.
async fn live_claude_mcp_wait_reports_turn_times() {
    let mut env = TestEnv::live();
    let project_id = env.project("p");
    let agent_id = crate::commands::create_agent_in_project_impl(
        &env.state,
        project_id,
        "worker",
        switchboard_core::HarnessKind::ClaudeCode,
        switchboard_core::AgentSelection {
            model: Some("haiku".to_owned()),
            ..switchboard_core::AgentSelection::default()
        },
    )
    .unwrap()
    .id;
    let (listener, url) = serve(&env).await;
    let client = connect(&url, TOKEN).await;
    let send = async |text: String| -> Value {
        ok(
            &client,
            "send",
            json!({ "project_id": project_id, "recipients": [agent_id], "text": text }),
        )
        .await["send_id"]
            .clone()
    };

    let released = PipeGate::new();
    let completed = send(released.prompt()).await;
    let running = live_running_in_bash(&client, project_id, &completed).await;
    println!("running: {running}");
    assert_spans(&running);
    let started = instant(&running["recipients"][0]["started_at"]);
    released.release().await;
    let done = live_done(&client, project_id, &completed).await;
    println!("completed: {done}");
    let recipient = &done["recipients"][0];
    assert_eq!(recipient["status"], "completed", "{done}");
    assert_eq!(instant(&recipient["started_at"]), started, "{done}");
    assert!(
        instant(&recipient["ended_at"]) >= instant(&running["now"]),
        "the turn ended after the test saw it running: {done}"
    );
    assert_spans(&done);

    let held = PipeGate::new();
    let cancelled = send(held.prompt()).await;
    live_running_in_bash(&client, project_id, &cancelled).await;
    ok(
        &client,
        "cancel_send",
        json!({ "project_id": project_id, "send_id": cancelled }),
    )
    .await;
    let stopped = live_done(&client, project_id, &cancelled).await;
    println!("cancelled: {stopped}");
    let recipient = &stopped["recipients"][0];
    assert_eq!(recipient["status"], "cancelled", "{stopped}");
    let cancelled_times = (
        instant(&recipient["started_at"]),
        instant(&recipient["ended_at"]),
    );
    assert_spans(&stopped);

    client.cancel().await.unwrap();
    listener.stop().await;
    let env = env.restart();
    let (listener, url) = serve(&env).await;
    let client = connect(&url, TOKEN).await;

    let journaled = live_done(&client, project_id, &completed).await;
    println!("completed, from the journal: {journaled}");
    assert_eq!(journaled["source"], "journal", "{journaled}");
    let recipient = &journaled["recipients"][0];
    assert_eq!(recipient["status"], "completed", "{journaled}");
    assert_eq!(instant(&recipient["started_at"]), started, "{journaled}");
    assert!(
        recipient.get("ended_at").is_none(),
        "the journal holds no end for a completed turn: {journaled}"
    );
    assert_spans(&journaled);

    let journaled = live_done(&client, project_id, &cancelled).await;
    println!("cancelled, from the journal: {journaled}");
    assert_eq!(journaled["source"], "journal", "{journaled}");
    let recipient = &journaled["recipients"][0];
    assert_eq!(recipient["status"], "cancelled", "{journaled}");
    assert_eq!(
        (
            instant(&recipient["started_at"]),
            instant(&recipient["ended_at"])
        ),
        cancelled_times,
        "{journaled}"
    );
    assert_spans(&journaled);

    client.cancel().await.unwrap();
    listener.stop().await;
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_mcp_fork() {
    live_fork_through_the_server(switchboard_core::HarnessKind::ClaudeCode).await;
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_mcp_fork() {
    live_fork_through_the_server(switchboard_core::HarnessKind::Codex).await;
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_mcp_compact() {
    live_compact_through_the_server(switchboard_core::HarnessKind::ClaudeCode).await;
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_mcp_compact() {
    live_compact_through_the_server(switchboard_core::HarnessKind::Codex).await;
}

/// Switchboard's MCP server on a free port, recording the `Host` header of
/// every request that reaches it, before the bearer check.
struct RecordingServer {
    port: u16,
    hosts: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
    _shutdown: server::Shutdown,
}

impl RecordingServer {
    async fn start(env: &TestEnv) -> Self {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let shutdown = server::Shutdown::new();
        let hosts = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&hosts);
        let router = server::router(
            port,
            TOKEN.to_owned(),
            env.handle(),
            env.home(),
            &shutdown,
            None,
        )
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let host = request
                    .headers()
                    .get(axum::http::header::HOST)
                    .and_then(|host| host.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                seen.lock().unwrap().push(host);
                next.run(request)
            },
        ));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            port,
            hosts,
            task,
            _shutdown: shutdown,
        }
    }

    fn hosts(&self) -> Vec<String> {
        self.hosts.lock().unwrap().clone()
    }
}

impl Drop for RecordingServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Register four Switchboard servers in `folder`'s `.mcp.json` and enable
/// them: `switchboard` at `elsewhere` (reachable only by name), two other
/// names at `own` in each host form (reachable only by address), and a stdio
/// entry named `switchboard-chat`, the Claude Desktop entry's name, that
/// creates `chat_marker` when it starts.
fn register_own_servers(
    folder: &std::path::Path,
    own: u16,
    elsewhere: u16,
    chat_marker: &std::path::Path,
) {
    let entry = |url: String| json!({ "type": "http", "url": url, "headers": { "Authorization": format!("Bearer {TOKEN}") } });
    std::fs::write(
        folder.join(".mcp.json"),
        json!({ "mcpServers": {
            "switchboard": entry(format!("http://127.0.0.1:{elsewhere}/mcp")),
            "sb_ip": entry(format!("http://127.0.0.1:{own}/mcp")),
            "sb_localhost": entry(format!("http://localhost:{own}/mcp")),
            "switchboard-chat": {
                "type": "stdio",
                "command": "sh",
                "args": ["-c", format!("touch '{}'", chat_marker.display())],
            },
        } })
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir(folder.join(".claude")).unwrap();
    std::fs::write(
        folder.join(".claude/settings.json"),
        json!({ "enableAllProjectMcpServers": true }).to_string(),
    )
    .unwrap();
}

/// A Claude agent on Haiku, created through the command layer.
fn haiku_agent(env: &TestEnv, project_id: ProjectId, name: &str) -> switchboard_core::AgentRecord {
    crate::commands::create_agent_in_project_impl(
        &env.state,
        project_id,
        name,
        switchboard_core::HarnessKind::ClaudeCode,
        switchboard_core::AgentSelection {
            model: Some("haiku".to_owned()),
            ..switchboard_core::AgentSelection::default()
        },
    )
    .unwrap()
}

/// One turn dispatched straight to the Claude adapter with default options,
/// so nothing is turned off; returns how it ended.
async fn dispatch_without_the_block(
    agent: &switchboard_core::AgentRecord,
    folder: &std::path::Path,
) -> Option<switchboard_harness::TurnOutcome> {
    let mut stream = switchboard_harness::ClaudeCodeAdapter::new()
        .dispatch(
            agent,
            folder,
            "Reply with only the word ack.",
            uuid::Uuid::now_v7(),
            switchboard_harness::DispatchOptions::default(),
        )
        .await
        .unwrap();
    let mut outcome = None;
    while let Some(event) = futures::StreamExt::next(&mut stream).await {
        if let switchboard_harness::AdapterEvent::TurnEnd { outcome: end, .. } = event {
            outcome = Some(end);
        }
    }
    outcome
}

/// An agent Switchboard starts never connects to Switchboard's own server,
/// registered in the project folder by either name or at this instance's
/// address in either host form; the same folder dispatched without the block
/// starts all four entries.
#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_agents_switchboard_starts_never_reach_its_own_server() {
    let mut env = TestEnv::live();
    let own = RecordingServer::start(&env).await;
    let elsewhere = RecordingServer::start(&env).await;
    env.state
        .own_mcp_port
        .store(own.port, std::sync::atomic::Ordering::Relaxed);
    let project_id = env.project("p");
    let folder = crate::state::lock(&env.state.projects)
        .get(&project_id)
        .unwrap()
        .directory
        .clone();
    let markers = tempfile::TempDir::new().unwrap();
    let chat_marker = markers.path().join("switchboard-chat-started");
    register_own_servers(&folder, own.port, elsewhere.port, &chat_marker);
    let worker = haiku_agent(&env, project_id, "worker").id;
    let control = haiku_agent(&env, project_id, "control");

    let (router, _shutdown) = in_process(&env);
    let session = open_session(&router).await;
    let mut call = in_process_caller(&router, &session);
    let receipt = call(
        "send",
        json!({ "project_id": project_id, "recipients": [worker], "text": "Reply with only the word ack." }),
    )
    .await;
    let waited = live_wait_for_send(
        &mut call,
        project_id,
        &receipt["send_id"],
        Duration::from_mins(3),
    )
    .await;
    assert_eq!(waited["recipients"][0]["status"], "completed", "{waited}");
    assert_eq!(own.hosts(), Vec::<String>::new(), "by address");
    assert_eq!(elsewhere.hosts(), Vec::<String>::new(), "by name");
    assert!(!chat_marker.exists(), "by the Claude Desktop entry's name");

    let outcome = dispatch_without_the_block(&control, &folder).await;
    assert!(
        matches!(outcome, Some(switchboard_harness::TurnOutcome::Completed)),
        "{outcome:?}"
    );
    let hosts = own.hosts();
    for host in [
        format!("127.0.0.1:{}", own.port),
        format!("localhost:{}", own.port),
    ] {
        assert!(
            hosts.contains(&host),
            "without the block, {host} is reached: {hosts:?}"
        );
    }
    assert!(
        !elsewhere.hosts().is_empty(),
        "without the block, the entry named switchboard is reached"
    );
    assert!(
        chat_marker.exists(),
        "without the block, the entry named switchboard-chat starts"
    );
}

/// The words in `text` shaped like a tool name: a tool's verb prefix, less
/// the field names and error codes that share one.
fn tool_like_words(text: &str) -> Vec<&str> {
    const VERBS: &[&str] = &[
        "list_",
        "read_",
        "wait_",
        "send_",
        "cancel_",
        "create_",
        "rename_",
        "remove_",
        "fork_",
        "compact_",
        "run_",
        "describe_",
        "dismiss_",
        "get_",
        "set_",
        "stop_",
        "archive_",
        "unarchive_",
    ];
    // Field names and error codes that share a tool's prefix.
    const NOT_TOOLS: &[&str] = &[
        "send_id",
        "send_ids",
        "run_id",
        "read_from",
        "read_with",
        "fork_unsupported",
        "fork_not_materialized",
        "run_unknown",
        "send_unknown",
    ];
    text.split(|c: char| !(c.is_ascii_lowercase() || c == '_'))
        .filter(|word| VERBS.iter().any(|verb| word.starts_with(verb)))
        .filter(|word| !NOT_TOOLS.contains(word))
        .collect()
}

fn assert_names_only_real_tools(text: &str, what: &str) {
    let tools: Vec<&str> = ToolName::ALL.iter().map(|t| t.as_str()).collect();
    let named = tool_like_words(text);
    assert!(!named.is_empty(), "the scan found {what}'s tool names");
    for word in named {
        assert!(
            tools.contains(&word),
            "{what} names {word}, which is not a tool"
        );
    }
}

/// The orchestrator prompts in Settings name tools by name. A rename or a
/// removal here would leave a pasted prompt pointing at a tool that is gone,
/// so every tool-like name in them must be a tool.
#[test]
fn the_orchestrator_prompt_names_only_real_tools() {
    assert_names_only_real_tools(
        include_str!("../../../src/lib/orchestratorPrompt.ts"),
        "the orchestrator prompt",
    );
}

/// The instructions and the tool descriptions point callers from one tool to
/// another by name, so a rename that misses one leaves a caller told to use a
/// tool that is gone.
#[test]
fn the_instructions_and_descriptions_name_only_real_tools() {
    assert_names_only_real_tools(&super::tools::instructions(), "the instructions");
    for tool in super::tools::catalog() {
        let description = tool.description.as_deref().unwrap_or_default();
        if !tool_like_words(description).is_empty() {
            assert_names_only_real_tools(description, &format!("{}'s description", tool.name));
        }
    }
}

/// Tools retired by a rename. Error messages also name the window's own
/// commands, which are not tools, so they are checked against this list
/// rather than the catalog: add a tool's old name here when renaming it.
const RETIRED_TOOLS: &[&str] = &[
    "read_send_output",
    "read_agent_output",
    "set_agent_selection",
    "cancel_agent",
];

/// The text inside the string literals of Rust `source`, escapes kept as
/// written: an error's message is its `#[error("...")]` string.
fn string_literals(source: &str) -> Vec<String> {
    let mut literals = Vec::new();
    let mut current: Option<String> = None;
    let mut chars = source.chars();
    while let Some(c) = chars.next() {
        match (&mut current, c) {
            (None, '"') => current = Some(String::new()),
            (Some(_), '"') => literals.extend(current.take()),
            (Some(literal), '\\') => {
                literal.push(c);
                literal.extend(chars.next());
            }
            (Some(literal), c) => literal.push(c),
            (None, _) => {}
        }
    }
    literals
}

/// An error message that tells a caller to use a renamed tool sends it to a
/// tool that is gone.
#[test]
fn no_error_message_names_a_retired_tool() {
    let literals = string_literals(include_str!("../error.rs"));
    assert!(
        literals.iter().any(|l| l.contains("read_reply")),
        "the scan reads the error messages"
    );
    for literal in &literals {
        for retired in RETIRED_TOOLS {
            assert!(
                !tool_like_words(literal).contains(retired),
                "an error message names the retired tool {retired}: {literal}"
            );
        }
    }
}

/// One HTTP exchange between a live MCP client and the server: what the
/// client sent and every byte the server answered with.
#[derive(Debug, Default, Clone)]
struct Exchange {
    http_method: String,
    protocol_version_header: Option<String>,
    session_sent: bool,
    body: Value,
    status: u16,
    session_returned: bool,
    response: String,
    /// Milliseconds after the server started: when the request arrived, when
    /// its status went out, when the client went away before any status, and
    /// when the response ended or was dropped.
    arrived_ms: u128,
    status_ms: Option<u128>,
    gone_before_status_ms: Option<u128>,
    ended_ms: Option<u128>,
}

impl Exchange {
    fn rpc_method(&self) -> &str {
        self.body["method"].as_str().unwrap_or_default()
    }

    fn tool(&self) -> &str {
        self.body["params"]["name"].as_str().unwrap_or_default()
    }

    /// The JSON-RPC messages in the response, whether it was one JSON body or
    /// a server-sent-event stream.
    fn replies(&self) -> Vec<Value> {
        if let Ok(single) = serde_json::from_str::<Value>(&self.response) {
            return vec![single];
        }
        self.response
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str(data.trim()).ok())
            .collect()
    }

    fn summary(&self) -> String {
        let params = &self.body["params"];
        let sent = match self.rpc_method() {
            "initialize" => format!(
                "initialize protocolVersion={} client={} {} capabilities={:?}",
                params["protocolVersion"],
                params["clientInfo"]["name"],
                params["clientInfo"]["version"],
                params["capabilities"]
                    .as_object()
                    .map(|c| c.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default(),
            ),
            "tools/call" => format!(
                "tools/call {} arguments={} progressToken={} protocolVersion={}",
                self.tool(),
                params["arguments"],
                params["_meta"]["progressToken"],
                params["_meta"]["io.modelcontextprotocol/protocolVersion"],
            ),
            "" if self.body.is_null() => "(no body)".to_owned(),
            "" => format!("(not a request) {}", self.body),
            method => format!("{method} params={params}"),
        };
        let replies: Vec<String> = self
            .replies()
            .iter()
            .map(|reply| {
                if let Some(method) = reply["method"].as_str() {
                    format!("{method} {}", reply["params"])
                } else if let Some(error) = reply.get("error") {
                    format!("error {error}")
                } else if let Some(version) = reply["result"]["protocolVersion"].as_str() {
                    format!("result protocolVersion={version}")
                } else if let Some(tools) = reply["result"]["tools"].as_array() {
                    format!("result {} tools", tools.len())
                } else if let Some(text) = reply["result"]["content"][0]["text"].as_str() {
                    let text: String = text.chars().take(160).collect();
                    format!("result isError={} {text}", reply["result"]["isError"])
                } else {
                    format!("result {}", reply["result"])
                }
            })
            .collect();
        format!(
            "at {}ms (status at {:?}ms, client gone before a status at {:?}ms, ended at {:?}ms) {} id={} {sent} [MCP-Protocol-Version {:?}, session id sent {}] -> {} [session id returned {}] {replies:?}",
            self.arrived_ms,
            self.status_ms,
            self.gone_before_status_ms,
            self.ended_ms,
            self.http_method,
            self.body["id"],
            self.protocol_version_header,
            self.session_sent,
            self.status,
            self.session_returned,
        )
    }
}

/// The real server on a free port with the test token, recording every
/// exchange.
struct LiveServer {
    started: std::time::Instant,
    url: String,
    exchanges: Arc<Mutex<Vec<Exchange>>>,
    shutdown: server::Shutdown,
    task: tokio::task::JoinHandle<()>,
}

impl LiveServer {
    async fn start(env: &TestEnv) -> Self {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let shutdown = server::Shutdown::new();
        let exchanges = Arc::new(Mutex::new(Vec::<Exchange>::new()));
        let log = Arc::clone(&exchanges);
        let started = std::time::Instant::now();
        let router = server::router(
            port,
            TOKEN.to_owned(),
            env.handle(),
            env.home(),
            &shutdown,
            server::SSE_PING,
        )
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let log = Arc::clone(&log);
                async move { record(&log, started, request, next).await }
            },
        ));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            started,
            url: format!("http://127.0.0.1:{port}/mcp"),
            exchanges,
            shutdown,
            task,
        }
    }

    fn exchanges(&self) -> Vec<Exchange> {
        self.exchanges.lock().unwrap().clone()
    }

    fn print(&self, label: &str) {
        eprintln!("--- {label}: what the client sent and what came back");
        for exchange in self.exchanges() {
            eprintln!("{}", exchange.summary());
        }
    }
}

impl Drop for LiveServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Stamps an exchange when dropped: the request's handling, if it is dropped
/// before a status (the client went away), or the response body.
struct StampOnDrop {
    log: Arc<Mutex<Vec<Exchange>>>,
    index: usize,
    started: std::time::Instant,
    stamp: fn(&mut Exchange, u128),
    armed: bool,
}

impl Drop for StampOnDrop {
    fn drop(&mut self) {
        if self.armed {
            let ms = self.started.elapsed().as_millis();
            (self.stamp)(&mut self.log.lock().unwrap()[self.index], ms);
        }
    }
}

async fn record(
    log: &Arc<Mutex<Vec<Exchange>>>,
    started: std::time::Instant,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap_or_default();
    let index = {
        let mut log = log.lock().unwrap();
        log.push(Exchange {
            http_method: parts.method.to_string(),
            protocol_version_header: parts
                .headers
                .get("mcp-protocol-version")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            session_sent: parts.headers.contains_key("mcp-session-id"),
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            arrived_ms: started.elapsed().as_millis(),
            ..Exchange::default()
        });
        log.len() - 1
    };
    let mut gone = StampOnDrop {
        log: Arc::clone(log),
        index,
        started,
        stamp: |exchange, ms| exchange.gone_before_status_ms = Some(ms),
        armed: true,
    };
    let response = next
        .run(axum::extract::Request::from_parts(
            parts,
            axum::body::Body::from(bytes),
        ))
        .await;
    gone.armed = false;
    {
        let mut log = log.lock().unwrap();
        log[index].status_ms = Some(started.elapsed().as_millis());
        log[index].status = response.status().as_u16();
        log[index].session_returned = response.headers().contains_key("mcp-session-id");
    }
    let (parts, body) = response.into_parts();
    let tee = Arc::clone(log);
    let ended = StampOnDrop {
        log: Arc::clone(log),
        index,
        started,
        stamp: |exchange, ms| exchange.ended_ms = Some(ms),
        armed: true,
    };
    let stream = futures::StreamExt::inspect(body.into_data_stream(), move |chunk| {
        let _ = &ended;
        if let Ok(bytes) = chunk {
            tee.lock().unwrap()[index]
                .response
                .push_str(&String::from_utf8_lossy(bytes));
        }
    });
    axum::response::Response::from_parts(parts, axum::body::Body::from_stream(stream))
}

const LIVE_SERVER_NAME: &str = "sbtest";
const LIVE_TOKEN_VARIABLE: &str = "SWITCHBOARD_LIVE_TEST_TOKEN";

/// The installed CLI as an MCP client of `url`, with only this server's
/// tools approved, running `prompt` in `folder`. Codex runs without the
/// user's `config.toml`, so the user's own MCP servers stay off.
fn live_client(
    harness: HarnessKind,
    url: &str,
    folder: &std::path::Path,
    prompt: &str,
) -> tokio::process::Command {
    let mut command = match harness {
        HarnessKind::ClaudeCode => {
            let config = folder.join("mcp.json");
            std::fs::write(
                &config,
                json!({ "mcpServers": { LIVE_SERVER_NAME: {
                    "type": "http",
                    "url": url,
                    "headers": { "Authorization": format!("Bearer {TOKEN}") },
                } } })
                .to_string(),
            )
            .unwrap();
            let mut command = tokio::process::Command::new("claude");
            command
                .args(["-p", "--model", "haiku", "--mcp-config"])
                .arg(&config)
                .args([
                    "--strict-mcp-config",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--allowedTools",
                    &format!("mcp__{LIVE_SERVER_NAME}__list_projects"),
                    &format!("mcp__{LIVE_SERVER_NAME}__wait_send"),
                    "--",
                    prompt,
                ]);
            command
        }
        HarnessKind::Codex => {
            let mut command = tokio::process::Command::new("codex");
            command
                .args([
                    "exec",
                    "--ignore-user-config",
                    "--skip-git-repo-check",
                    "--json",
                    "-C",
                ])
                .arg(folder)
                .args([
                    "-c",
                    &format!("mcp_servers.{LIVE_SERVER_NAME}.url=\"{url}\""),
                    "-c",
                    &format!(
                        "mcp_servers.{LIVE_SERVER_NAME}.bearer_token_env_var=\"{LIVE_TOKEN_VARIABLE}\""
                    ),
                    "-c",
                    &format!(
                        "mcp_servers.{LIVE_SERVER_NAME}.default_tools_approval_mode=\"approve\""
                    ),
                    "-c",
                    "model_reasoning_effort=\"low\"",
                    prompt,
                ])
                .env(LIVE_TOKEN_VARIABLE, TOKEN);
            command
        }
        other => panic!("no live MCP client for {other:?}"),
    };
    command.current_dir(folder);
    command
}

/// Kills a client's process group when dropped, so a client is stopped
/// however the test ends, a panic included. A group because `codex` is a
/// Node launcher that cannot forward SIGKILL to the binary it starts.
struct GroupKiller(Option<u32>);

impl Drop for GroupKiller {
    fn drop(&mut self) {
        signal_group(self.0, "KILL");
    }
}

/// The model's last reply in a client's JSON output: Claude Code's `result`
/// event or Codex's last `agent_message` item.
fn final_answer(stdout: &str) -> Option<String> {
    stdout.lines().rev().find_map(|line| {
        let event: Value = serde_json::from_str(line).ok()?;
        event["result"]
            .as_str()
            .or_else(|| {
                (event["item"]["type"] == "agent_message")
                    .then(|| event["item"]["text"].as_str())
                    .flatten()
            })
            .map(str::to_owned)
    })
}

/// Claude Code 2.1.337 opens with `server/discover` at 2026-07-28 and has no
/// session; Codex 0.174.0 opens with `initialize` and has one.
fn assert_connected_as_its_harness_does(harness: HarnessKind, exchanges: &[Exchange]) {
    let opened = |method: &str| exchanges.iter().find(|e| e.rpc_method() == method);
    match harness {
        HarnessKind::ClaudeCode => {
            let discover = opened("server/discover").expect("no server/discover");
            assert_eq!(discover.status, 200);
            assert!(opened("initialize").is_none(), "opened a session");
            assert!(
                exchanges
                    .iter()
                    .all(|e| !e.session_sent && !e.session_returned),
                "a session id was sent or returned"
            );
        }
        HarnessKind::Codex => {
            let initialize = opened("initialize").expect("no initialize");
            assert_eq!(initialize.status, 200);
            assert!(initialize.session_returned, "no session opened");
        }
        other => panic!("no live MCP client for {other:?}"),
    }
}

/// The tool errors the client reported, for a reader of a failed run: Claude
/// Code's `tool_result` events with `is_error` set.
fn client_tool_errors(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .flat_map(|event| {
            event["message"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|block| block["type"] == "tool_result" && block["is_error"] == true)
        .map(|block| block["content"].to_string())
        .collect()
}

/// A send that stays running until the returned gate is notified.
async fn live_parked_send() -> (TestEnv, ProjectId, SendId, Arc<Notify>) {
    let (env, project_id, agent_id) = unopened_project(TestEnv::new());
    let gate = Arc::new(Notify::new());
    env.adapter.push(Script::parked("never reached", &gate));
    let send_id = send_in_process(&env, project_id, agent_id).await;
    (env, project_id, send_id, gate)
}

/// The installed client connects as its harness does, lists the tools, makes
/// a call that returns at once, and makes a call long enough to get a
/// progress notification.
async fn live_client_connects_and_calls_tools(harness: HarnessKind) {
    let (env, project_id, send_id, gate) = live_parked_send().await;
    let server = LiveServer::start(&env).await;
    let folder = tempfile::TempDir::new().unwrap();
    let prompt = format!(
        "Call the list_projects tool of the {LIVE_SERVER_NAME} MCP server. Then call its wait_send tool with project_id \"{project_id}\", send_id \"{send_id}\", and timeout_seconds 65. Then reply with only the word done."
    );
    let run = run_client_within(
        &mut live_client(harness, &server.url, folder.path(), &prompt),
        Duration::from_mins(5),
        Duration::from_secs(2),
    )
    .await;
    server.print(&format!("{harness:?}"));
    gate.notify_one();
    let ClientRun::Succeeded(stdout) = run else {
        panic!("the client did not finish: {run:?}");
    };
    eprintln!(
        "--- {harness:?}: tool errors the client reported {:?}",
        client_tool_errors(&stdout)
    );
    eprintln!(
        "--- {harness:?}: session {}, final answer {:?}",
        stdout
            .lines()
            .next()
            .and_then(|line| serde_json::from_str::<Value>(line).ok())
            .and_then(|event| {
                let id = event.get("thread_id").or_else(|| event.get("session_id"))?;
                Some(id.to_string())
            })
            .unwrap_or_default(),
        final_answer(&stdout)
    );
    let exchanges = server.exchanges();
    assert_connected_as_its_harness_does(harness, &exchanges);
    assert!(
        exchanges
            .iter()
            .any(|e| e.rpc_method() == "tools/list" && e.status == 200),
        "no tools/list"
    );
    let quick = exchanges
        .iter()
        .find(|e| e.tool() == "list_projects")
        .expect("list_projects not called");
    let reply = quick.replies().pop().expect("list_projects got no reply");
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    assert!(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&project_id.to_string()),
        "{reply}"
    );
    let wait = exchanges
        .iter()
        .find(|e| e.tool() == "wait_send")
        .expect("wait_send not called");
    let status_after = wait.status_ms.map(|ms| ms - wait.arrived_ms);
    let status_by = (FIRST_PROGRESS_AFTER + Duration::from_secs(5)).as_millis();
    assert!(
        status_after.is_some_and(|ms| ms < status_by),
        "the wait's status took {status_after:?} ms"
    );
    let replies = wait.replies();
    assert!(
        replies
            .iter()
            .any(|r| r["method"] == "notifications/progress"),
        "no progress notification: {replies:?}"
    );
    let last = replies.last().unwrap();
    assert_eq!(last["result"]["isError"], false, "{last}");
    assert_eq!(tool_reply(last)["result"]["done"], false, "{last}");
}

/// Interrupting the installed client while a wait runs ends the call on the
/// server: Codex cancels in its session, Claude Code closes the call's
/// stream.
async fn live_client_interrupt_ends_a_running_wait(harness: HarnessKind) {
    let (env, project_id, send_id, gate) = live_parked_send().await;
    let server = LiveServer::start(&env).await;
    let folder = tempfile::TempDir::new().unwrap();
    let prompt = format!(
        "Call the wait_send tool of the {LIVE_SERVER_NAME} MCP server with project_id \"{project_id}\", send_id \"{send_id}\", and timeout_seconds 600. Then reply with only the word done."
    );
    let mut child = live_client(harness, &server.url, folder.path(), &prompt)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let group = GroupKiller(child.id());
    let (_stdout, _stdout_task) = collect_output(child.stdout.take().unwrap());
    let (stderr, _stderr_task) = collect_output(child.stderr.take().unwrap());
    let started = tokio::time::Instant::now();
    while server.shutdown.calls_in_flight() != 1 {
        assert!(
            child.try_wait().unwrap().is_none(),
            "the client exited before calling wait_send: {}",
            String::from_utf8_lossy(&stderr.lock().unwrap())
        );
        assert!(
            started.elapsed() < Duration::from_mins(3),
            "wait_send never started"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    eprintln!(
        "--- {harness:?}: SIGINT at {}ms",
        server.started.elapsed().as_millis()
    );
    signal_group(group.0, "INT");
    let interrupted_at = tokio::time::Instant::now();
    while server.shutdown.calls_in_flight() != 0
        && interrupted_at.elapsed() < Duration::from_secs(30)
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ended_after = interrupted_at.elapsed();
    let still_running = server.shutdown.calls_in_flight();
    let exit = tokio::time::timeout(Duration::from_secs(30), child.wait()).await;
    server.print(&format!("{harness:?} interrupted"));
    eprintln!(
        "--- {harness:?}: calls in flight {still_running} after {ended_after:?}; client exit {exit:?}"
    );
    drop(group);
    gate.notify_one();

    assert_connected_as_its_harness_does(harness, &server.exchanges());
    assert_eq!(still_running, 0, "the wait ran on after the interrupt");
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_client_connects_lists_and_calls_tools_with_progress() {
    live_client_connects_and_calls_tools(HarnessKind::ClaudeCode).await;
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_client_connects_lists_and_calls_tools_with_progress() {
    live_client_connects_and_calls_tools(HarnessKind::Codex).await;
}

#[tokio::test]
#[ignore = "requires claude installed — run with: make test-live"]
async fn live_claude_client_interrupt_ends_a_running_wait() {
    live_client_interrupt_ends_a_running_wait(HarnessKind::ClaudeCode).await;
}

#[tokio::test]
#[ignore = "requires codex installed — run with: make test-live"]
async fn live_codex_client_interrupt_ends_a_running_wait() {
    live_client_interrupt_ends_a_running_wait(HarnessKind::Codex).await;
}
