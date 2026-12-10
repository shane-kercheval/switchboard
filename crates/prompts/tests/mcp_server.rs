//! Hermetic end-to-end test of the MCP provider against an **in-process** rmcp
//! Streamable-HTTP server on an ephemeral port. A real HTTP round-trip through
//! the official SDK on both ends — no external server, runs in `make test`/CI.
//!
//! Exercised through the public `PromptService` API (the same surface the app
//! drives), so this covers config parse → keychain bearer resolve → connect →
//! `prompts/list` (paginated) → cache, and `prompts/get` render + error mapping.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;

use rmcp::ServerHandler;
use rmcp::model::{
    ErrorCode, ErrorData, GetPromptRequestParams, GetPromptResponse, GetPromptResult,
    ListPromptsResult, PaginatedRequestParams, Prompt, PromptArgument, PromptMessage, Role,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use switchboard_prompts::{InMemorySecretStore, PromptError, PromptService, SecretStore};
use tempfile::TempDir;

/// A tiny prompts-only MCP server. `list_prompts` returns two prompts across two
/// pages (to exercise `nextCursor`); `get_prompt` echoes the `who` argument into
/// text and rejects a missing required argument with `-32602`.
#[derive(Clone)]
struct TestPromptServer;

impl ServerHandler for TestPromptServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_prompts().build())
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let cursor = request.and_then(|r| r.cursor);
        match cursor.as_deref() {
            None => Ok(ListPromptsResult {
                next_cursor: Some("page-2".into()),
                ..ListPromptsResult::with_all_items(vec![Prompt::new(
                    "greet",
                    Some("Greet someone"),
                    Some(vec![
                        PromptArgument::new("who")
                            .with_description("who to greet")
                            .with_required(true),
                    ]),
                )])
            }),
            Some("page-2") => Ok(ListPromptsResult::with_all_items(vec![Prompt::new(
                "farewell",
                Some("Say goodbye"),
                None,
            )])),
            Some(_) => Ok(ListPromptsResult::default()),
        }
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        match request.name.as_str() {
            "greet" => {
                let who = request
                    .arguments
                    .as_ref()
                    .and_then(|a| a.get("who"))
                    .and_then(|v| v.as_str());
                match who {
                    Some(who) => Ok(GetPromptResult::new(vec![PromptMessage::new_text(
                        Role::User,
                        format!("Hello, {who}!"),
                    )])
                    .into()),
                    None => Err(ErrorData::new(
                        ErrorCode::INVALID_PARAMS,
                        "missing required argument: who",
                        None,
                    )),
                }
            }
            other => Err(ErrorData::new(
                ErrorCode::INVALID_PARAMS,
                format!("unknown prompt: {other}"),
                None,
            )),
        }
    }
}

/// Bind the in-process server on an ephemeral port; return its `/mcp` URL.
async fn spawn_server() -> String {
    serve(prompt_router()).await
}

fn prompt_router() -> axum::Router {
    let service = StreamableHttpService::new(
        || Ok(TestPromptServer),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );
    axum::Router::new().nest_service("/mcp", service)
}

async fn serve(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}/mcp")
}

/// A `PromptService` with one local prompt and one MCP provider (`team` → `url`),
/// bearer stored in the secret store.
fn service_with(url: &str, bearer: &str) -> (TempDir, PromptService) {
    let tmp = TempDir::new().unwrap();
    let prompts_dir = tmp.path().join("prompts");
    std::fs::create_dir(&prompts_dir).unwrap();
    std::fs::write(
        prompts_dir.join("note.md"),
        "---\nname: note\ndescription: a local note\n---\nLocal body\n",
    )
    .unwrap();

    let config_path = tmp.path().join("config.yaml");
    std::fs::write(
        &config_path,
        format!(
            "mcp_providers:\n  - name: team\n    transport:\n      type: http\n      url: {url}\n"
        ),
    )
    .unwrap();

    let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
    secrets.set("team", bearer).unwrap();
    let service = PromptService::new(config_path, prompts_dir, None, secrets);
    (tmp, service)
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_local_and_paginated_mcp_prompts() {
    let url = spawn_server().await;
    let (_tmp, service) = service_with(&url, "any-bearer");

    service.sync().await;
    let prompts = service.list();

    // Local prompt + both MCP prompts (across two pages) are all present.
    let by_id: Vec<String> = prompts
        .iter()
        .map(|p| format!("{}:{}", p.provider, p.name))
        .collect();
    assert!(
        by_id.contains(&"local:note".to_owned()),
        "missing local: {by_id:?}"
    );
    assert!(
        by_id.contains(&"team:greet".to_owned()),
        "missing page 1: {by_id:?}"
    );
    assert!(
        by_id.contains(&"team:farewell".to_owned()),
        "missing page 2 (pagination not followed): {by_id:?}"
    );

    // MCP prompt metadata is mapped (required flag preserved).
    let greet = prompts.iter().find(|p| p.name == "greet").unwrap();
    assert_eq!(greet.arguments.len(), 1);
    assert!(greet.arguments[0].required);

    // The provider's status reflects a successful build.
    let info = service.list_mcp_providers();
    assert_eq!(info.len(), 1);
    assert_eq!(info[0].name, "team");
    assert!(info[0].has_token);
    assert_eq!(
        info[0].status,
        switchboard_prompts::ProviderStatus::Ok { prompt_count: 2 }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn renders_mcp_prompt_server_side() {
    let url = spawn_server().await;
    let (_tmp, service) = service_with(&url, "any-bearer");

    let args = BTreeMap::from([("who".to_owned(), "Ada".to_owned())]);
    let rendered = service.render("team", "greet", &args).await.unwrap();
    assert_eq!(rendered.text, "Hello, Ada!");
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_required_arg_maps_to_actionable_error() {
    let url = spawn_server().await;
    let (_tmp, service) = service_with(&url, "any-bearer");

    // No `who` supplied → server returns -32602 → mapped to McpInvalidArguments,
    // surfacing the server's message (which names the argument).
    let err = service
        .render("team", "greet", &BTreeMap::new())
        .await
        .unwrap_err();
    match err {
        PromptError::McpInvalidArguments { name, message, .. } => {
            assert_eq!(name, "greet");
            assert!(message.contains("who"), "message: {message}");
        }
        other => panic!("expected McpInvalidArguments, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unreachable_provider_contributes_nothing_without_breaking_local() {
    // Port 1 is reserved/closed → connection refused.
    let (_tmp, service) = service_with("http://127.0.0.1:1/mcp", "any-bearer");

    service.sync().await;
    // Scope to non-built-in prompts: a real service always lists the built-in
    // library, which is irrelevant to this MCP-resilience assertion.
    let names: Vec<String> = service
        .list()
        .into_iter()
        .filter(|p| p.provider != switchboard_prompts::BUILTIN_PROVIDER)
        .map(|p| p.name)
        .collect();

    // The down provider drops out silently; the local prompt is unaffected.
    assert_eq!(names, vec!["note".to_owned()]);
}

/// Records the `protocolVersion` of every `initialize` request the server
/// receives, then passes the request on unchanged.
async fn record_initialize(
    State(seen): State<Arc<Mutex<Vec<String>>>>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    if let Ok(message) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && message["method"] == "initialize"
    {
        let version = message["params"]["protocolVersion"].as_str().unwrap_or("");
        seen.lock().unwrap().push(version.to_owned());
    }
    next.run(Request::from_parts(parts, axum::body::Body::from(bytes)))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn initialize_asks_for_the_newest_version_that_has_an_initialize_handshake() {
    // 2026-07-28 has no `initialize`; asking for it in one relies on every
    // prompt server negotiating down.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let router = prompt_router().layer(axum::middleware::from_fn_with_state(
        Arc::clone(&seen),
        record_initialize,
    ));
    let url = serve(router).await;
    let (_tmp, service) = service_with(&url, "any-bearer");

    service.sync().await;

    let seen = seen.lock().unwrap().clone();
    assert!(!seen.is_empty(), "the client sent no initialize");
    assert!(
        seen.iter().all(|version| version == "2025-11-25"),
        "initialize asked for {seen:?}"
    );
}

/// A server whose prompt list never ends: every page names a next one.
#[derive(Clone)]
struct EndlessPromptServer;

impl ServerHandler for EndlessPromptServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_prompts().build())
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let page: usize = request
            .and_then(|r| r.cursor)
            .and_then(|cursor| cursor.strip_prefix("page-")?.parse().ok())
            .unwrap_or(0);
        Ok(ListPromptsResult {
            next_cursor: Some(format!("page-{}", page + 1)),
            ..ListPromptsResult::with_all_items(vec![Prompt::new(
                format!("prompt-{page}"),
                None::<String>,
                None,
            )])
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_list_past_the_page_limit_errors_and_says_why() {
    let service = StreamableHttpService::new(
        || Ok(EndlessPromptServer),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );
    let url = serve(axum::Router::new().nest_service("/mcp", service)).await;
    let (_tmp, service) = service_with(&url, "any-bearer");

    service.sync().await;

    let info = service.list_mcp_providers();
    match &info[0].status {
        switchboard_prompts::ProviderStatus::Errored { message } => assert!(
            message.contains("returned more than 64 pages of prompts"),
            "unexpected message: {message}"
        ),
        other => panic!("expected Errored, got {other:?}"),
    }
    assert!(
        service.list().iter().all(|p| p.provider != "team"),
        "a partial list was published"
    );
}
