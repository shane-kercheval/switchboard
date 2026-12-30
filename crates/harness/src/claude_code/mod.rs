pub mod config;
pub(crate) mod facets;
pub(crate) mod report_findings;
pub mod session_file;
pub mod skills;

pub use session_file::load_claude_transcript;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use async_trait::async_trait;
use chrono::Utc;
use switchboard_core::{AgentId, AgentRecord, SessionLocator};
use tokio::io::AsyncBufReadExt;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::sync::CancellationToken;

use crate::adapter::{DispatchError, EventStream, HarnessAdapter};
use crate::events::{AdapterEvent, FailureKind, TurnId, TurnOutcome};
use crate::model_list;
use crate::own_mcp::{CLAUDE_DESKTOP_ENTRY_NAME, OWN_MCP_SERVER_NAME, OwnMcpServer};
use crate::parser::{self, ParseOutcome, ParserState, StreamMode, UsageSeed};

/// Adapter for Claude Code (`claude -p`). Spawns a `claude` subprocess,
/// feeds the prompt as a positional argument, and maps the stream-json output
/// into `AdapterEvent`s.
///
/// For testing, construct with `with_binary_path(path)` pointing to the
/// `fake_claude` fixture binary — the adapter's behaviour is identical;
/// only the binary changes.
pub struct ClaudeCodeAdapter {
    claude_binary_path: PathBuf,
    /// Lazily-resolved `claude --version`, cached for the lifetime of the
    /// adapter. Empty string caches a failed/absent probe (version is
    /// display-only). Mirrors the Antigravity pattern.
    cached_version: OnceLock<String>,
    /// Directories passed as `--add-dir` on every dispatch, widening Claude's
    /// working-directory set beyond the agent's cwd. Production grants the
    /// filesystem root (see [`Self::new`]); the live suite constructs an
    /// adapter with no grants as the negative control that proves the
    /// out-of-cwd read fence is real (`with_working_directory_grants`).
    working_directory_grants: Vec<PathBuf>,
    /// Overrides this process's `$HOME` as the home Claude's session files are
    /// resolved under and the child runs with. `None` in production. See
    /// [`Self::home`] and [`Self::with_home_dir`].
    home_dir: Option<PathBuf>,
}

/// The production working-directory grant: the filesystem root.
///
/// Switchboard stages attachments in the user-global store, outside every
/// agent's cwd, and since Claude 2.1.257 the user setting
/// `permissions.blockReadsOutsideWorkingDirectories` refuses such reads even
/// under `--dangerously-skip-permissions` — it is one of the CLI's
/// `bypassImmune` circuit breakers, and a `--settings` override does not switch
/// it off. Verified @ 2.1.257: with the setting on, `Read` of a staged file is
/// denied and the turn still ends `success`; with `--add-dir /` it reads. The
/// root rather than the store's attachments directory because Switchboard's
/// posture is already every permission check skipped, and its users read
/// across repos and worktrees from an agent routinely; a narrower grant would
/// fence those reads for anyone who has the setting on. With the setting off
/// (the default) it changes nothing we measured — same reads, same timing, no
/// stderr (3 runs each), and default Grep/Glob scope unchanged — but it is not
/// inert: a granted directory also bounds Bash `cd` and is scanned for skills
/// and two plugin settings keys. G33 enumerates those and which are accepted;
/// do not restate this as "a no-op." The setting is user-scope by design;
/// nothing here infers why a user set it. See harness-behavior.md §3.7 / G33.
fn root_grant() -> &'static [PathBuf] {
    static ROOT: LazyLock<Vec<PathBuf>> = LazyLock::new(|| vec![PathBuf::from("/")]);
    &ROOT
}

impl ClaudeCodeAdapter {
    /// Production constructor. Uses `claude` from PATH and grants the
    /// filesystem root as a working directory (see [`root_grant`]).
    pub fn new() -> Self {
        Self {
            claude_binary_path: PathBuf::from("claude"),
            cached_version: OnceLock::new(),
            working_directory_grants: root_grant().to_vec(),
            home_dir: None,
        }
    }

    /// Override the binary path — used by tests to inject the `fake_claude` fixture binary.
    pub fn with_binary_path(path: impl Into<PathBuf>) -> Self {
        Self {
            claude_binary_path: path.into(),
            cached_version: OnceLock::new(),
            working_directory_grants: root_grant().to_vec(),
            home_dir: None,
        }
    }

    /// Replace the `--add-dir` grants. Test seam: the live suite passes an
    /// empty list to dispatch *without* the root grant and prove the read
    /// fence denies the staged attachment — the negative control that keeps
    /// the fence test from passing vacuously. Production never calls this.
    #[must_use]
    pub fn with_working_directory_grants(mut self, grants: Vec<PathBuf>) -> Self {
        self.working_directory_grants = grants;
        self
    }

    /// Resolve session files under `home` and run the child with `HOME=home`,
    /// in place of this process's `$HOME`. Test seam, so a test can stage the
    /// session file the child resumes. Production never calls this.
    #[must_use]
    pub fn with_home_dir(mut self, home: impl Into<PathBuf>) -> Self {
        self.home_dir = Some(home.into());
        self
    }

    /// The home one dispatch resolves every session file under and runs the
    /// child with — the override, else this process's `$HOME` (read as an
    /// `OsString`, so a non-UTF-8 home is not lost). Resolved **once** per
    /// dispatch and passed everywhere: the adapter reads the session file the
    /// child will resume, to choose `--resume` and to learn the child's cost
    /// seed, so the two must agree on one home by construction. `None` when
    /// `$HOME` is unset, which reads as "no session file".
    fn home(&self) -> Option<PathBuf> {
        self.home_dir
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
    }
}

impl Default for ClaudeCodeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HarnessAdapter for ClaudeCodeAdapter {
    fn probe(&self) -> Result<(), DispatchError> {
        crate::subprocess::probe_binary(&self.claude_binary_path)
    }

    fn version(&self) -> Option<String> {
        let raw = self.cached_version.get_or_init(|| {
            crate::subprocess::fetch_version(&self.claude_binary_path).unwrap_or_default()
        });
        crate::subprocess::parse_cli_version(raw)
    }

    async fn dispatch(
        &self,
        agent: &AgentRecord,
        cwd: &Path,
        prompt: &str,
        turn_id: TurnId,
        options: crate::DispatchOptions,
    ) -> Result<EventStream, DispatchError> {
        // Claude Code emits `SessionMeta` from its `system/init` stream event
        // on every dispatch — no first-turn gating — so
        // `options.is_first_dispatch_after_attach` has nothing to do here.
        // `options.cancel_token` IS used: it's watched in the producer's
        // `select!` to cancel the turn.
        //
        // Fail closed unless this Claude agent has a Uuid session locator.
        // Without one `build_args` emits no session flags at all, so claude
        // mints its own session id — one Switchboard never learns. The turn
        // looks successful and every later send silently starts a fresh
        // session, so the agent quietly loses its memory forever.
        //
        // The guard covers a *missing* locator as well as a fork's, because
        // both produce that identical silent failure. (Locator-`None` is a
        // legitimate pre-first-turn state for Codex/Antigravity — but no other
        // harness reaches this adapter, and `Project::register_agent` always
        // pre-mints a locator for Claude, so here it only means a corrupted
        // registry.) Unreachable via core's APIs; this is the boundary that
        // keeps corruption loud instead of silent.
        if !matches!(agent.session_locator, Some(SessionLocator::Uuid(_))) {
            return Err(DispatchError::InvalidAgentState(format!(
                "Claude agent {} has no session locator{} — refusing to dispatch \
                 a turn that would start an untracked session",
                agent.id,
                if agent.forked_from_session.is_some() {
                    " (and carries fork provenance)"
                } else {
                    ""
                }
            )));
        }
        let binary = crate::subprocess::resolve_binary(&self.claude_binary_path)?;
        let home = self.home();
        let args = build_args(&BuildArgsInput {
            agent,
            invocation: Invocation::Prompt(prompt),
            cwd,
            chrome: options.chrome_integration,
            home: home.as_deref(),
            grants: &self.working_directory_grants,
            own_mcp_server: options.own_mcp_server,
        });

        spawn_stream(
            &binary,
            &args,
            cwd,
            agent,
            turn_id,
            StreamMode::Send,
            home.as_deref(),
            options.cancel_token,
        )
        .await
    }

    /// Compact this agent's conversation. Shares every dispatch flag with a
    /// send — resume, model, effort, compaction limit, chrome, `--add-dir`,
    /// `--include-partial-messages` — because the summarization call is real,
    /// billed work that must run under the model the user chose for this agent.
    ///
    /// `options.is_first_dispatch_after_attach` is ignored, for the same reason
    /// `dispatch` ignores it: Claude re-emits `SessionMeta` from `system/init`
    /// on every invocation, including this one.
    ///
    /// Fails closed when the agent has no resolvable session file. A compaction
    /// is never a session's first dispatch, so an absent file means either a
    /// never-dispatched agent or a fork whose materializing turn has not run —
    /// and letting the CLI proceed would mint a fresh session whose entire
    /// contents are one failed compaction, or silently branch a fork as the side
    /// effect of a maintenance action. The app layer refuses earlier with better
    /// copy; this is the boundary that makes the guarantee structural.
    async fn compact(
        &self,
        agent: &AgentRecord,
        cwd: &Path,
        turn_id: TurnId,
        options: crate::DispatchOptions,
    ) -> Result<EventStream, DispatchError> {
        let Some(SessionLocator::Uuid(session_id)) = &agent.session_locator else {
            return Err(DispatchError::InvalidAgentState(format!(
                "Claude agent {} has no session locator — there is no conversation to compact",
                agent.id
            )));
        };
        let home = self.home();
        if !home
            .as_deref()
            .is_some_and(|home| session_exists_in(home, cwd, session_id))
        {
            return Err(DispatchError::InvalidAgentState(format!(
                "Claude agent {} has no session file yet — there is no conversation to compact",
                agent.id
            )));
        }
        let binary = crate::subprocess::resolve_binary(&self.claude_binary_path)?;
        let args = build_args(&BuildArgsInput {
            agent,
            invocation: Invocation::Compact,
            cwd,
            chrome: options.chrome_integration,
            home: home.as_deref(),
            grants: &self.working_directory_grants,
            own_mcp_server: options.own_mcp_server,
        });
        spawn_stream(
            &binary,
            &args,
            cwd,
            agent,
            turn_id,
            StreamMode::Compaction,
            home.as_deref(),
            options.cancel_token,
        )
        .await
    }

    /// Ask Claude what is occupying this agent's context window. Shares every
    /// dispatch flag with a send for the same reason `compact` does — the report
    /// measures the window the agent's own model runs in, so it must be
    /// requested under that model's configuration.
    ///
    /// Unlike a compaction this costs nothing: the CLI answers `/context`
    /// locally, with no model call. Its `result` still reports cost — zero on a
    /// fresh session, the session's seeded totals on a resumed one — and the
    /// parser discards all of it.
    ///
    /// Fails closed with no session file, and resumes rather than forks, for the
    /// reasons spelled out on `compact` — a maintenance action must never mint a
    /// session or materialize a fork as a side effect.
    async fn context_report(
        &self,
        agent: &AgentRecord,
        cwd: &Path,
        turn_id: TurnId,
        options: crate::DispatchOptions,
    ) -> Result<EventStream, DispatchError> {
        let Some(SessionLocator::Uuid(session_id)) = &agent.session_locator else {
            return Err(DispatchError::InvalidAgentState(format!(
                "Claude agent {} has no session locator — there is no context to report on",
                agent.id
            )));
        };
        let home = self.home();
        if !home
            .as_deref()
            .is_some_and(|home| session_exists_in(home, cwd, session_id))
        {
            return Err(DispatchError::InvalidAgentState(format!(
                "Claude agent {} has no session file yet — there is no context to report on",
                agent.id
            )));
        }
        let binary = crate::subprocess::resolve_binary(&self.claude_binary_path)?;
        let args = build_args(&BuildArgsInput {
            agent,
            invocation: Invocation::Context,
            cwd,
            chrome: options.chrome_integration,
            home: home.as_deref(),
            grants: &self.working_directory_grants,
            own_mcp_server: options.own_mcp_server,
        });
        spawn_stream(
            &binary,
            &args,
            cwd,
            agent,
            turn_id,
            StreamMode::ContextReport,
            home.as_deref(),
            options.cancel_token,
        )
        .await
    }
}

/// Spawn `claude` with `args` and return the parsed event stream. Shared by
/// `dispatch` and `compact`: the process handling (process group, null stdin,
/// kill-on-drop, the producer task) is identical for both, and only the
/// argument list and the parser's [`StreamMode`] differ.
///
/// The usage seed is read **before** the spawn: the process appends its own
/// `cost-state` record on exit, and a fast dispatch could otherwise be read back
/// as its own seed. An operation whose usage is discarded reads none
/// ([`StreamMode::reports_usage`]).
///
/// `home` is the dispatch's resolved home (see [`ClaudeCodeAdapter::home`]):
/// the child runs with it as `HOME`, the directory its session file was
/// resolved under. In production that is the value it would inherit anyway.
#[allow(clippy::too_many_arguments)]
async fn spawn_stream(
    binary: &Path,
    args: &[String],
    cwd: &Path,
    agent: &AgentRecord,
    turn_id: TurnId,
    mode: StreamMode,
    home: Option<&Path>,
    cancel_token: CancellationToken,
) -> Result<EventStream, DispatchError> {
    let usage_seed = if mode.reports_usage() {
        read_usage_seed_for(args, cwd, home).await
    } else {
        UsageSeed::Empty
    };
    let mut command = tokio::process::Command::new(binary);
    if let Some(home) = home {
        command.env("HOME", home);
    }
    command
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Null stdin: we never write to it, and an open stdin can stall a
        // harness on an interactive read or a pipe-full deadlock.
        .stdin(Stdio::null())
        // Belt-and-suspenders teardown: `kill_on_drop` fires only when
        // `child` is dropped, which happens if the producer task itself is
        // dropped/aborted. Intentional cancellation flows through
        // `cancel_token` (watched in `run_producer`), which kills
        // the whole process group; `kill_on_drop` just covers the
        // producer-task-teardown edge.
        .kill_on_drop(true);
    crate::subprocess::apply_path_env(&mut command);
    // Own process group so `killpg` (in the cancel path) tears down the
    // entire subprocess tree, not just the spawned PID.
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|e| crate::subprocess::map_spawn_error(e, cwd))?;

    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();

    tokio::spawn(run_producer(
        child,
        stdout,
        stderr,
        tx,
        turn_id,
        agent.id,
        agent.effort.clone(),
        mode,
        usage_seed,
        cancel_token,
    ));

    Ok(Box::pin(UnboundedReceiverStream::new(rx)))
}

/// Which session a `claude -p` argv resumes, read back out of the argv so the
/// seed is looked up for exactly the session the CLI will seed from — the parent
/// on a fork's materializing turn, the agent's own session otherwise.
#[derive(Debug, PartialEq, Eq)]
enum ResumeTarget {
    /// No `--resume`: the invocation starts a session, so nothing is seeded.
    None,
    Session(uuid::Uuid),
    /// `--resume` with a missing or non-UUID value: the CLI resumes something
    /// this adapter cannot identify.
    Invalid,
}

/// Only flags before the `--` separator count, so a prompt can never be read as
/// one.
fn resume_target(args: &[String]) -> ResumeTarget {
    let flags = args.split(|arg| arg == "--").next().unwrap_or_default();
    let Some(at) = flags.iter().position(|arg| arg == "--resume") else {
        return ResumeTarget::None;
    };
    match flags.get(at + 1).and_then(|value| value.parse().ok()) {
        Some(session_id) => ResumeTarget::Session(session_id),
        None => ResumeTarget::Invalid,
    }
}

/// What this invocation's session cost counters will start from: nothing when it
/// resumes no session, otherwise the resumed session file's last `cost-state`
/// (see [`UsageSeed`]) under the dispatch's resolved `home`. Read off the async
/// runtime, since the file is on disk and can be large.
async fn read_usage_seed_for(args: &[String], cwd: &Path, home: Option<&Path>) -> UsageSeed {
    let session_id = match resume_target(args) {
        ResumeTarget::None => return UsageSeed::Empty,
        ResumeTarget::Invalid => return UsageSeed::Unknown,
        ResumeTarget::Session(session_id) => session_id,
    };
    let Some(home) = home.map(Path::to_path_buf) else {
        return UsageSeed::Unknown;
    };
    let cwd = cwd.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let Ok(canonical) = cwd.canonicalize() else {
            return UsageSeed::Unknown;
        };
        let path = claude_session_file_path(&home, &canonical, &session_id);
        session_file::read_usage_seed(&path, &session_id)
    })
    .await
    .unwrap_or(UsageSeed::Unknown)
}

/// What a `claude -p` invocation asks the CLI to do. The two forms share every
/// flag and differ only in the positional — which is exactly the property the
/// `compaction_argv_matches_send_argv_except_the_positional` test pins, so the
/// two cannot drift as flags are added.
#[derive(Clone, Copy)]
enum Invocation<'a> {
    /// An ordinary turn carrying the user's message.
    Prompt(&'a str),
    /// Compact the agent's existing conversation. See
    /// [`ClaudeCodeAdapter::compact`].
    Compact,
    /// Report what is occupying the agent's context window. See
    /// [`ClaudeCodeAdapter::context_report`].
    Context,
}

/// Everything one `claude -p` invocation is built from. A struct rather than
/// positional parameters so the one production call site reads by name and a
/// test can override only the field it is about.
#[derive(Clone, Copy)]
struct BuildArgsInput<'a> {
    agent: &'a AgentRecord,
    invocation: Invocation<'a>,
    cwd: &'a Path,
    /// Enables the Claude in Chrome browser tools for this turn.
    chrome: bool,
    /// The dispatch's resolved home (see [`ClaudeCodeAdapter::home`]); `None`
    /// means there is no home to find a session file under.
    home: Option<&'a Path>,
    /// Emitted as `--add-dir` entries (see [`root_grant`]).
    grants: &'a [PathBuf],
    /// Turned off for this run through `--settings` (see [`own_server_deny_list`]).
    own_mcp_server: Option<OwnMcpServer>,
}

/// The one `--settings` object of a run, or `None` when the run needs none.
/// Everything a run sets goes in here: Claude Code takes one `--settings`, and a
/// second flag would replace the first.
///
/// `auto_limit_model` is the model to keep on Claude Code's own compaction
/// limit, as `--model` receives it. Only a per-model `auto` overrides a size
/// saved for that model in Claude Code; `--autocompact auto` and a top-level
/// `auto` leave it in force. Verified @ 2.1.358 (`docs/harness-behavior.md`
/// §3.3).
fn run_settings(own: Option<OwnMcpServer>, auto_limit_model: Option<&str>) -> Option<String> {
    let mut settings = serde_json::Map::new();
    if let Some(own) = own {
        settings.insert("deniedMcpServers".to_owned(), own_server_deny_list(own));
    }
    if let Some(model) = auto_limit_model {
        settings.insert(
            "modelSettings".to_owned(),
            serde_json::json!({ model: { "autoCompactWindow": "auto" } }),
        );
    }
    (!settings.is_empty()).then(|| serde_json::Value::Object(settings).to_string())
}

/// The `deniedMcpServers` setting that keeps a run off Switchboard's own MCP
/// server.
///
/// `deniedMcpServers` merges across every settings source, the flag included,
/// and a denied server is never started, so the run gets neither its tools nor
/// its instructions. Each entry takes one matcher: the names catch the entries
/// the setup copy produces, the Claude Desktop one included, and the URL
/// patterns catch an HTTP entry renamed by the user. A stdio bridge to the
/// server (`mcp-remote`) under another name is not caught.
/// `--disallowedTools` is not a substitute: it hides the tools but the server
/// still connects and its instructions still reach the model. Verified @ 2.1.321
/// on a turn, a resume, a fork, and `/context`, with entries from a folder's
/// `.mcp.json` and from `~/.claude.json`. Compaction passes the same arguments
/// as a turn, which `maintenance_argv_matches_send_argv_except_the_positional`
/// tests.
fn own_server_deny_list(own: OwnMcpServer) -> serde_json::Value {
    let mut denied = vec![
        serde_json::json!({ "serverName": OWN_MCP_SERVER_NAME }),
        serde_json::json!({ "serverName": CLAUDE_DESKTOP_ENTRY_NAME }),
    ];
    denied.extend(
        own.url_patterns()
            .into_iter()
            .map(|pattern| serde_json::json!({ "serverUrl": pattern })),
    );
    denied.into()
}

fn build_args(input: &BuildArgsInput<'_>) -> Vec<String> {
    let BuildArgsInput {
        agent,
        invocation,
        cwd,
        chrome,
        home,
        grants,
        own_mcp_server,
    } = *input;
    let mut args = vec![
        "-p".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--include-partial-messages".to_owned(),
        "--verbose".to_owned(),
        "--dangerously-skip-permissions".to_owned(),
    ];
    if let Some(SessionLocator::Uuid(session_id)) = &agent.session_locator {
        // --session-id creates a new session with the given UUID (first turn).
        // --resume continues an existing session (all subsequent turns).
        // Claude Code stores sessions at ~/.claude/projects/<encoded-cwd>/<uuid>.jsonl;
        // we check that path to pick the right flag. The `cwd` used for the
        // session-path lookup must be the SAME cwd we pass to the
        // subprocess — claude computes its own session-storage path from
        // its actual cwd, so any divergence here means we look in the
        // wrong place and pass `--session-id` when we should `--resume`.
        //
        // Only the prompt arms consult the file — the maintenance invocations
        // resume their own session whatever the answer — so short-circuit rather
        // than stat a path whose result those arms discard.
        let exists = matches!(invocation, Invocation::Prompt(_))
            && home.is_some_and(|home| session_exists_in(home, cwd, session_id));
        match (invocation, exists, agent.forked_from_session) {
            // An ordinary resume, reached two ways.
            //
            // A send takes it once the agent's own session file exists. A forked
            // agent lands here for every turn after its first, so the fork flags
            // appear exactly once in its lifetime even though the provenance
            // field is never cleared.
            //
            // A compaction or a context report takes it **unconditionally**,
            // whatever the file says. Neither is ever a session's first dispatch
            // — there would be nothing to compact or to measure — and neither
            // may materialize a fork as the side effect of a maintenance action:
            // Claude's fork is a turn that needs a prompt, and these carry none.
            // Both operations refuse before spawning when the file is absent,
            // which is where the actionable error comes from; this pattern is
            // what makes "a maintenance action can neither mint nor fork a
            // session" true by construction rather than by call order. If the file vanishes in between, claude reports an
            // unresumable session and the turn fails cleanly — which is the
            // right failure, unlike silently branching or minting one.
            (Invocation::Compact | Invocation::Context, _, _)
            | (Invocation::Prompt(_), true, _) => {
                args.push("--resume".to_owned());
                args.push(session_id.to_string());
            }
            // An unmaterialized fork: resume the PARENT and branch, landing the
            // branch on this agent's own pre-generated id. Claude enforces this
            // exact trio — `--session-id` alongside `--resume`/`--continue`
            // without `--fork-session` aborts with "--session-id can only be
            // used with --continue or --resume if --fork-session is also
            // specified" (2.1.226).
            //
            // Deriving fork-vs-resume from file existence (rather than
            // consuming a flag) is what makes this idempotent: if this dispatch
            // dies before Claude creates the file, the next send retries the
            // fork; once the file exists, the arm above takes over permanently.
            // Nothing to persist, nothing to roll back. Caveat: that reasoning
            // treats the file as present-or-absent — a *truncated* file (killed
            // mid-copy) reads as present. See harness-behavior.md §3.5 for
            // whether that state is reachable.
            (Invocation::Prompt(_), false, Some(parent_session)) => {
                args.push("--resume".to_owned());
                args.push(parent_session.to_string());
                args.push("--session-id".to_owned());
                args.push(session_id.to_string());
                args.push("--fork-session".to_owned());
            }
            // First turn of an ordinary agent: create the session under our id.
            (Invocation::Prompt(_), false, None) => {
                args.push("--session-id".to_owned());
                args.push(session_id.to_string());
            }
        }
    }
    // Per-agent selection (sent every turn when set; unset → harness default).
    // `--model` takes an alias (`sonnet`/`opus`) or a full id; `--effort` takes
    // a reasoning level. Both must go BEFORE the `--` below — see the note.
    if let Some(model) = &agent.model {
        args.push("--model".to_owned());
        args.push(model.clone());
    }
    if let Some(effort) = &agent.effort {
        args.push("--effort".to_owned());
        args.push(effort.clone());
    }
    // The agent's compaction limit: a size through its flag, `auto` through the
    // settings below. With no model set, `auto` names no model to set it for, so
    // Claude Code applies the size saved for the model it runs, if one exists.
    let size = model_list::compaction_size_in_effect(agent);
    if let Some(size) = size {
        args.push("--autocompact".to_owned());
        args.push(size.tokens.to_string());
    }
    // Browser tools, from the user-global preference. Stated in both directions
    // so dispatch always says what it means rather than inheriting a default
    // from somewhere else. Probed @ 2.1.251: Claude Code's own persisted
    // "Chrome enabled by default" (`claudeInChromeDefaultEnabled`) does **not**
    // reach `-p` at all — with it on and no flag, zero browser tools load — so
    // `--no-chrome` is defensive rather than load-bearing today. Kept because it
    // costs nothing (both flags ship since 2.0.72) and holds if that setting
    // ever starts applying headlessly.
    args.push(if chrome { "--chrome" } else { "--no-chrome" }.to_owned());
    // Working-directory grants, before the `--` below like every other flag.
    for grant in grants {
        args.push("--add-dir".to_owned());
        args.push(grant.to_string_lossy().into_owned());
    }
    let auto_limit_model = agent.model.as_deref().filter(|_| size.is_none());
    if let Some(settings) = run_settings(own_mcp_server, auto_limit_model) {
        args.push("--settings".to_owned());
        args.push(settings);
    }
    // `claude -p` takes the prompt as a positional. Pass it last, after a `--`
    // end-of-options separator, so a prompt beginning with `-` (e.g. a markdown
    // bullet) is not parsed as an unknown flag — without it `claude` aborts with
    // `unknown option '- …'` before any model call. Verified against claude 2.1.162.
    // Any flag added later must be pushed BEFORE this `--`, or it lands as a
    // positional alongside the prompt.
    args.push("--".to_owned());
    args.push(match invocation {
        Invocation::Prompt(prompt) => claude_transport_prompt(prompt),
        // Bare and UNESCAPED, deliberately: `claude_transport_prompt`'s leading
        // space exists to stop the CLI intercepting a user's slash-leading
        // *message* as a command, and that rule is load-bearing — it is also
        // what keeps a user-typed `/compact` from reaching Codex and Antigravity,
        // where the model answers with a fabricated "compacted" and nothing
        // compacts (harness-behavior §3.9). So a compaction does not carve an
        // exception out of the escape; it is a separate operation whose
        // positional never passes through it.
        Invocation::Compact => COMPACT_COMMAND.to_owned(),
        // Bare and unescaped for the same reason, and with the same
        // consequence if it were not: a space-prefixed `/context` would reach
        // the model as a message, and the model would answer it with a
        // fabricated breakdown rather than the CLI's measurement.
        Invocation::Context => CONTEXT_COMMAND.to_owned(),
    });
    args
}

/// The exact positional a compaction sends. Claude also accepts
/// `/compact <instructions>`; custom instructions are deliberately out of scope,
/// so this is the whole argument.
const COMPACT_COMMAND: &str = "/compact";

/// The exact positional a context report sends. `/context` takes no arguments.
const CONTEXT_COMMAND: &str = "/context";

/// The exact text handed to `claude -p` for a given dispatch prompt.
///
/// Claude's headless CLI still routes a bare slash-leading positional through
/// its interactive command parser (`/plugin`, `/context`, unknown commands), so
/// the model may never see a plain Switchboard message. A single leading ASCII
/// space bypasses that parser without changing the message's meaning. This lives
/// at the adapter boundary: the journal and frontend retain the user's exact
/// text, and every dispatch source (compose, prompt, workflow, forward) gets the
/// same literal-message contract.
///
/// **Public because the transcript merge must reproduce it.** Correlating a
/// journaled send against the prompt Claude recorded is an exact string
/// comparison, and the session file holds *this* text, not the journal's. A
/// second, drifting copy of the rule in the merge is precisely the bug that
/// motivated exporting it — the merge calls this instead of guessing at
/// normalization.
#[must_use]
pub fn claude_transport_prompt(prompt: &str) -> String {
    if prompt.starts_with('/') {
        format!(" {prompt}")
    } else {
        prompt.to_owned()
    }
}

/// Whether `session_id` has a session file for `cwd` under `home`.
fn session_exists_in(home: &Path, cwd: &Path, session_id: &uuid::Uuid) -> bool {
    let Ok(canonical) = cwd.canonicalize() else {
        return false;
    };
    claude_session_file_path(home, &canonical, session_id).exists()
}

/// Compute the canonical Claude Code session-file path. Claude Code stores
/// sessions at `<home>/.claude/projects/<encoded-cwd>/<uuid>.jsonl` where the
/// encoded cwd replaces every character outside `[A-Za-z0-9-]` with `-` (see
/// [`encode_cwd`]). For example, `/Users/x/repo/.switchboard/projects/<id>` is
/// encoded as `-Users-x-repo--switchboard-projects-<id>` — the leading dot of
/// `.switchboard` becomes a dash, producing the double-dash `--switchboard`.
///
/// **Caller contract.** `cwd` must be a *canonical* absolute path (no
/// symlinks, no `..`). The attach-flow caller resolves cwd via
/// `Directory::at(...)` which canonicalizes; pass `directory.path` directly.
/// Passing a non-canonical cwd produces a wrong encoding and the lookup will
/// miss the real session file.
#[must_use]
pub fn claude_session_file_path(home: &Path, cwd: &Path, session_id: &uuid::Uuid) -> PathBuf {
    let encoded = encode_cwd(cwd);
    home.join(".claude")
        .join("projects")
        .join(&encoded)
        .join(format!("{session_id}.jsonl"))
}

/// Longest encoded directory name Claude Code emits before it truncates and
/// appends a hash of the full path (`sQ` in the CLI bundle).
const MAX_ENCODED_LEN: usize = 200;

/// Encodes a canonical absolute path the way Claude Code does for its
/// session-storage directory naming.
///
/// Getting this rule exactly right is load-bearing: any mismatch causes the
/// adapter to think a session file is missing and pass `--session-id`, which
/// claude rejects with "Session ID … is already in use" on subsequent turns,
/// stranding the agent permanently (the check is a filesystem lookup, so it
/// fails identically on every retry and across app restarts).
///
/// The CLI's rule, read out of the 2.1.226 bundle:
///
/// ```js
/// bes = e => e.replace(/[^a-zA-Z0-9]/g, "-")
/// gw  = e => { let t = bes(e); return t.length <= sQ ? t
///              : `${t.slice(0, sQ)}-${T$g(e)}` }          // sQ = 200
/// T$g = e => Math.abs(xdt(e)).toString(36)
/// xdt = e => { let t = 0; for (…) t = (t << 5) - t + e.charCodeAt(r) | 0; return t }
/// ```
///
/// Three details that a "replace the separators" reading misses, each of which
/// produces the permanent-strand failure above:
///
/// - **Every** non-alphanumeric collapses, not just `/` and `.` — `_` and
///   spaces included, so `switchboard-mcp_oauth` lives under `…-mcp-oauth`.
/// - The regex has no `u` flag, so it runs over **UTF-16 code units**: an
///   astral character (emoji) becomes *two* dashes, not one. Hence
///   `encode_utf16` rather than `chars`.
/// - Names longer than 200 characters are truncated and suffixed with a
///   base-36 Java-style string hash **of the untruncated path**.
///
/// Known remaining divergence: the CLI NFC-normalizes the path first, and this
/// does not. A decomposed (NFD) path — which macOS produces routinely — still
/// resolves to the wrong directory. Closing that needs a Unicode-normalization
/// dependency; see the note in `docs/harness-behavior.md`.
fn encode_cwd(canonical: &Path) -> String {
    let raw = canonical.to_string_lossy();
    let encoded: String = raw
        .encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() => char::from(byte),
            _ => '-',
        })
        .collect();
    if encoded.len() <= MAX_ENCODED_LEN {
        return encoded;
    }
    // `encoded` is all ASCII, so byte-slicing at 200 is char-safe and matches
    // the CLI's `slice(0, 200)` over UTF-16 units.
    format!(
        "{}-{}",
        &encoded[..MAX_ENCODED_LEN],
        java_string_hash_base36(&raw)
    )
}

/// `Math.abs(xdt(path)).toString(36)` — the suffix Claude Code appends to a
/// truncated directory name. `xdt` is the classic `h = h * 31 + c` string hash
/// evaluated over UTF-16 code units with JavaScript's `| 0` int32 truncation at
/// every step, so every operation here wraps.
fn java_string_hash_base36(raw: &str) -> String {
    let hash = raw.encode_utf16().fold(0i32, |acc, unit| {
        acc.wrapping_shl(5)
            .wrapping_sub(acc)
            .wrapping_add(i32::from(unit))
    });
    // `Math.abs(-2147483648)` is 2147483648 in JS (the result is a double, not
    // an int32), which `unsigned_abs` reproduces exactly.
    to_base36(hash.unsigned_abs())
}

fn to_base36(mut value: u32) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_owned();
    }
    let mut out = Vec::new();
    while value > 0 {
        out.push(char::from(DIGITS[(value % 36) as usize]));
        value /= 36;
    }
    out.iter().rev().collect()
}

// Parallels the Codex producer: a single per-line control-flow loop
// plus the cancel and post-loop terminal handling. Splitting it would fragment
// that flow without improving readability.
// Arg count matches the Codex producer, which carries the same allow:
// the params are independent handles (child, pipes, tx, ids, dispatched effort,
// usage seed, cancel token) with no meaningful grouping — bundling them into a struct here
// would add a type without removing a decision.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn run_producer(
    mut child: tokio::process::Child,
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
    tx: tokio::sync::mpsc::UnboundedSender<AdapterEvent>,
    turn_id: TurnId,
    agent_id: AgentId,
    dispatched_effort: Option<String>,
    mode: StreamMode,
    usage_seed: UsageSeed,
    cancel_token: CancellationToken,
) {
    // Drain stderr concurrently; prevents pipe-full deadlock if the subprocess
    // writes to stderr while we block reading stdout. The shared `stderr_tail`
    // buffer captures the last few lines for inclusion in failure messages.
    let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::with_capacity(
        crate::subprocess::STDERR_TAIL_CAPACITY,
    )));
    let stderr_task = tokio::spawn(crate::subprocess::drain_stderr(
        stderr,
        agent_id,
        turn_id,
        Arc::clone(&stderr_tail),
        "claude",
    ));

    let mut terminal_seen = false;
    // Set when the cancellation token fires. On cancel the adapter kills the
    // subprocess group and ends the stream WITHOUT a terminal event — the
    // dispatcher synthesizes `TurnEnd { Cancelled { source } }` (it owns the
    // cancel outcome; a binary token can't carry the source). So the cancel
    // path must skip the truncation synthesis below.
    let mut cancelled = false;
    let mut parser_state =
        ParserState::for_stream(mode, dispatched_effort.clone()).with_usage_seed(usage_seed);

    let mut lines = tokio::io::BufReader::new(stdout).lines();

    loop {
        // `select!` over the next-line read AND the cancellation token, so a
        // parked read (a buffering harness producing no output yet) does not
        // block noticing a cancel.
        let line = tokio::select! {
            line = lines.next_line() => line,
            () = cancel_token.cancelled() => {
                cancelled = true;
                break;
            }
        };
        match line {
            Ok(Some(line)) => {
                let outcome = parser::parse_line(&line, turn_id, agent_id, &mut parser_state);
                let events = match outcome {
                    ParseOutcome::Event(event) => vec![event],
                    ParseOutcome::Events(events) => events,
                    ParseOutcome::Skip => continue,
                    ParseOutcome::Error(msg) => {
                        let outcome = TurnOutcome::Failed {
                            kind: FailureKind::AdapterFailure,
                            message: format!("malformed JSON from harness: {msg}"),
                        };
                        // Preserve already-folded whole-dispatch telemetry
                        // (usage/spend/ids) when cycles completed before the
                        // glitch — same rule as the dirty-exit gate below;
                        // bare terminal only when nothing was folded.
                        let event = parser_state
                            .take_final_turn_end(turn_id, outcome.clone())
                            .unwrap_or_else(|| AdapterEvent::TurnEnd {
                                turn_id,
                                outcome,
                                ended_at: Utc::now(),
                                usage: None,
                                context_window_source: None,
                                stable_message_id: None,
                                first_message_id: parser_state
                                    .first_assistant_message_id()
                                    .map(str::to_owned),
                                spend: None,
                                model: None,
                                effort: dispatched_effort.clone(),
                            });
                        let _ = tx.send(event);
                        terminal_seen = true;
                        break;
                    }
                };
                for event in events {
                    // Only failure terminals arrive mid-stream (error result,
                    // auth failure, malformed JSON): a successful `result`
                    // folds into parser state instead, because a
                    // background-agent dispatch emits one `result` per
                    // internal cycle with irregular timing and only the
                    // stream ending reliably bounds the turn. The Completed
                    // terminal is emitted at stdout EOF below, gated on the
                    // child's exit status.
                    if matches!(&event, AdapterEvent::TurnEnd { .. }) {
                        terminal_seen = true;
                    }
                    let _ = tx.send(event);
                }
                if terminal_seen {
                    break;
                }
            }
            Ok(None) => break, // stdout EOF
            Err(e) => {
                let outcome = TurnOutcome::Failed {
                    kind: FailureKind::AdapterFailure,
                    message: format!("stdout read error: {e}"),
                };
                // Same folded-telemetry preservation as the malformed-JSON arm.
                let event = parser_state
                    .take_final_turn_end(turn_id, outcome.clone())
                    .unwrap_or_else(|| AdapterEvent::TurnEnd {
                        turn_id,
                        outcome,
                        ended_at: Utc::now(),
                        usage: None,
                        context_window_source: None,
                        stable_message_id: None,
                        first_message_id: parser_state
                            .first_assistant_message_id()
                            .map(str::to_owned),
                        spend: None,
                        model: None,
                        effort: dispatched_effort.clone(),
                    });
                let _ = tx.send(event);
                terminal_seen = true;
                break;
            }
        }
    }

    if cancelled {
        // Cancellation path: kill the subprocess group (SIGTERM → grace →
        // SIGKILL, leaving Claude's session file resumable with the incomplete
        // turn absent) and end the stream with NO terminal event. The
        // dispatcher synthesizes the `Cancelled` terminal. Kill *before*
        // awaiting the stderr drain: a parked subprocess still holds stderr
        // open, so awaiting the drain first would block until the kill anyway.
        crate::subprocess::terminate_then_kill(&mut child).await;
        let _ = stderr_task.await;
        return;
    }

    // Wait for the stderr drain to finish before reading the tail — gives the
    // drain task a chance to capture any final lines after stdout EOF.
    let _ = stderr_task.await;

    if terminal_seen {
        // A failure terminal was already emitted mid-stream; just reap.
        if let Err(e) = child.wait().await {
            tracing::warn!(
                %turn_id,
                agent_id = %agent_id,
                error = %e,
                "failed to wait on harness subprocess"
            );
        }
        return;
    }

    // Stdout EOF with no terminal emitted: this is the happy-path terminal
    // point. Reap FIRST — the terminal outcome is gated on the exit status,
    // because a folded intermediate `result` is not proof the dispatch
    // finished: a kill between background-agent cycles leaves a Completed
    // stash behind, and emitting it would silently feed forwards/workflows a
    // partial answer as authoritative. Stdout has already closed, so exit is
    // imminent and this wait adds no meaningful latency (~0.5s measured,
    // including Stop-hook teardown — see harness-behavior.md §6 @ 2.1.198).
    let wait_result = child.wait().await;
    let outcome = match &wait_result {
        Ok(status) if status.success() => TurnOutcome::Completed,
        Ok(status) => {
            let exit_desc = status.code().map_or_else(
                || "was killed by a signal".to_owned(),
                |code| format!("exited with code {code}"),
            );
            let stderr_msg = crate::subprocess::format_stderr_tail(&stderr_tail);
            let message = if stderr_msg.is_empty() {
                format!("harness {exit_desc} after an intermediate result — dispatch incomplete")
            } else {
                format!(
                    "harness {exit_desc} after an intermediate result — dispatch incomplete; stderr: {stderr_msg}"
                )
            };
            TurnOutcome::Failed {
                kind: FailureKind::HarnessError,
                message,
            }
        }
        Err(e) => {
            tracing::warn!(
                %turn_id,
                agent_id = %agent_id,
                error = %e,
                "failed to wait on harness subprocess"
            );
            TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                message: format!("failed to reap harness subprocess: {e}"),
            }
        }
    };
    // The folded final `result` (whole-dispatch telemetry) with the gated
    // outcome; when no successful result was ever folded, the stream contract
    // still guarantees exactly one terminal via truncation synthesis.
    let event = parser_state
        .take_final_turn_end(turn_id, outcome)
        .unwrap_or_else(|| {
            synthesize_truncation_turn_end(
                turn_id,
                &stderr_tail,
                parser_state.first_assistant_message_id().map(str::to_owned),
                dispatched_effort.clone(),
            )
        });
    let _ = tx.send(event);
}

/// Build the synthesized `TurnEnd(Failed)` event emitted when stdout EOFs
/// without a terminal `result` event. Includes the captured stderr tail so
/// the consumer can see the underlying cause (auth error, flag rejection).
fn synthesize_truncation_turn_end(
    turn_id: TurnId,
    stderr_tail: &Mutex<VecDeque<String>>,
    first_message_id: Option<String>,
    dispatched_effort: Option<String>,
) -> AdapterEvent {
    let stderr_msg = crate::subprocess::format_stderr_tail(stderr_tail);
    let message = if stderr_msg.is_empty() {
        "harness exited without terminal result event (no stderr captured)".to_owned()
    } else {
        format!("harness exited without terminal result event; stderr: {stderr_msg}")
    };
    AdapterEvent::TurnEnd {
        turn_id,
        outcome: TurnOutcome::Failed {
            kind: FailureKind::AdapterFailure,
            message,
        },
        ended_at: Utc::now(),
        usage: None,
        context_window_source: None,
        stable_message_id: None,
        // Carry the dedup identity if the turn produced any assistant message
        // before crashing — so its `Failed` row matches the on-disk copy.
        first_message_id,
        spend: None,
        model: None,
        // A failed turn still ran at the dispatched effort — carry it so the
        // Failed row matches the on-disk copy the way `model` does.
        effort: dispatched_effort,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use switchboard_core::HarnessKind;
    use uuid::Uuid;

    /// Production-shaped inputs for a test dispatch: a plain prompt, no
    /// browser tools, the root grant. Override the field under test with
    /// struct-update syntax.
    fn input<'a>(agent: &'a AgentRecord, cwd: &'a Path, home: &'a Path) -> BuildArgsInput<'a> {
        BuildArgsInput {
            agent,
            invocation: Invocation::Prompt("hi"),
            cwd,
            chrome: false,
            home: Some(home),
            grants: root_grant(),
            own_mcp_server: Some(OwnMcpServer::new(47821)),
        }
    }

    fn agent_with_session(session_id: Uuid) -> AgentRecord {
        AgentRecord {
            model: None,
            effort: None,
            model_choices: Vec::new(),
            effort_choices: Vec::new(),
            compaction_limit: None,
            forked_from_session: None,
            id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            name: "test".to_owned(),
            harness: HarnessKind::ClaudeCode,
            session_locator: Some(SessionLocator::Uuid(session_id)),
            created_at: chrono::Utc::now(),
        }
    }

    /// The exact shape that stranded a real agent: a cwd containing `_`, with
    /// the session file where Claude Code actually writes it. Before the fix
    /// this picked `--session-id`, which claude rejects with "Session ID … is
    /// already in use", failing every turn forever.
    #[test]
    fn build_args_resumes_when_the_cwd_contains_an_underscore() {
        let home = tempfile::TempDir::new().unwrap();
        let root = tempfile::TempDir::new().unwrap();
        let project = root.path().join("switchboard-mcp_oauth");
        std::fs::create_dir_all(&project).unwrap();
        let canonical = project.canonicalize().unwrap();
        let session_id = Uuid::now_v7();

        // Directory name spelled out the way Claude Code spells it, rather than
        // via `encode_cwd` — otherwise this test cannot fail.
        let encoded: String = canonical
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        assert!(
            encoded.contains("switchboard-mcp-oauth"),
            "fixture must exercise the underscore case, got {encoded}"
        );
        let session_dir = home.path().join(".claude").join("projects").join(&encoded);
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join(format!("{session_id}.jsonl")), "").unwrap();

        let agent = agent_with_session(session_id);
        let args = build_args(&input(&agent, &canonical, home.path()));

        assert!(args.contains(&"--resume".to_owned()));
        assert!(!args.contains(&"--session-id".to_owned()));
    }

    #[test]
    fn session_exists_in_encodes_path_and_detects_file() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let session_id = Uuid::now_v7();

        assert!(
            !session_exists_in(home.path(), project.path(), &session_id),
            "no file yet"
        );

        let canonical = project.path().canonicalize().unwrap();
        let encoded = encode_cwd(&canonical);
        let session_dir = home.path().join(".claude").join("projects").join(&encoded);
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join(format!("{session_id}.jsonl")), "").unwrap();

        assert!(
            session_exists_in(home.path(), project.path(), &session_id),
            "file exists now"
        );
    }

    #[test]
    fn build_args_uses_session_id_when_no_file() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert!(args.contains(&"--session-id".to_owned()));
        assert!(!args.contains(&"--resume".to_owned()));
    }

    #[test]
    fn build_args_uses_resume_when_session_file_exists() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let session_id = Uuid::now_v7();
        let agent = agent_with_session(session_id);

        let canonical = project.path().canonicalize().unwrap();
        let encoded = encode_cwd(&canonical);
        let session_dir = home.path().join(".claude").join("projects").join(&encoded);
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join(format!("{session_id}.jsonl")), "").unwrap();

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert!(args.contains(&"--resume".to_owned()));
        assert!(!args.contains(&"--session-id".to_owned()));
    }

    /// Write an empty session file where Claude Code would put it, so
    /// `build_args` sees the agent's session as materialized.
    fn materialize_session(home: &Path, cwd: &Path, session_id: Uuid) {
        let canonical = cwd.canonicalize().unwrap();
        let session_dir = home
            .join(".claude")
            .join("projects")
            .join(encode_cwd(&canonical));
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join(format!("{session_id}.jsonl")), "").unwrap();
    }

    #[test]
    fn maintenance_argv_matches_send_argv_except_the_positional() {
        // The property that keeps them from drifting: a maintenance invocation
        // runs with the agent's *entire* dispatch configuration — resume, model,
        // effort, compaction limit, chrome, --add-dir,
        // --include-partial-messages — because it acts on the conversation the user configured that way. (A compaction's
        // summarization is real billed work under the chosen model; a context
        // report measures the window that model runs in.) Any flag a future
        // change adds to a send lands on both, or this fails.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let session_id = Uuid::now_v7();
        materialize_session(home.path(), project.path(), session_id);
        for limit in ["500k", "auto"] {
            let agent = AgentRecord {
                model: Some("claude-opus-5".to_owned()),
                effort: Some("high".to_owned()),
                compaction_limit: Some(limit.to_owned()),
                ..agent_with_session(session_id)
            };

            let send = build_args(&BuildArgsInput {
                chrome: true,
                ..input(&agent, project.path(), home.path())
            });

            for (invocation, positional) in [
                (Invocation::Compact, "/compact"),
                (Invocation::Context, "/context"),
            ] {
                let args = build_args(&BuildArgsInput {
                    invocation,
                    chrome: true,
                    ..input(&agent, project.path(), home.path())
                });

                assert_eq!(
                    send.len(),
                    args.len(),
                    "same argv shape for {positional}: {send:?} vs {args:?}"
                );
                assert_eq!(
                    send[..send.len() - 1],
                    args[..args.len() - 1],
                    "every flag identical for {positional}; only the positional may differ"
                );
                assert_eq!(
                    args.last().map(String::as_str),
                    Some(positional),
                    "bare and UNESCAPED — the transport space-prefix is never on this path"
                );
                assert_eq!(args[args.len() - 2], "--");
                // The lists above would also be equal if none carried the limit.
                assert_eq!(
                    limit_in(&args),
                    match limit {
                        "auto" => Limit::Auto("claude-opus-5".to_owned()),
                        _ => Limit::Size("500000".to_owned()),
                    },
                    "{positional} on {limit}"
                );
            }
        }
    }

    /// What an argument list tells Claude Code about the compaction limit.
    #[derive(Debug, PartialEq)]
    enum Limit {
        Nothing,
        Size(String),
        Auto(String),
    }

    fn limit_in(args: &[String]) -> Limit {
        let sep = args.iter().position(|arg| arg == "--").unwrap();
        let values_of = |flag: &str| -> Vec<&String> {
            args[..sep]
                .iter()
                .zip(&args[1..sep])
                .filter(|(name, _)| *name == flag)
                .map(|(_, value)| value)
                .collect()
        };
        let settings = values_of("--settings");
        assert!(settings.len() <= 1, "one --settings at most: {args:?}");
        let models = settings
            .first()
            .map(|text| serde_json::from_str::<serde_json::Value>(text).unwrap())
            .and_then(|settings| settings.get("modelSettings").cloned());
        match (values_of("--autocompact")[..].first(), models) {
            (None, None) => Limit::Nothing,
            (Some(size), None) => Limit::Size((*size).clone()),
            (None, Some(models)) => {
                let (model, setting) = models.as_object().unwrap().iter().next().unwrap();
                assert_eq!(
                    models,
                    serde_json::json!({ model: { "autoCompactWindow": "auto" } }),
                    "one model and one key, so nothing else saved in Claude Code changes"
                );
                assert!(setting.is_object());
                Limit::Auto(model.clone())
            }
            both => panic!("a size and `auto` at once: {both:?}"),
        }
    }

    #[test]
    fn build_args_passes_the_compaction_limit_in_effect() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let auto = |model: &str| Limit::Auto(model.to_owned());
        let size = |tokens: &str| Limit::Size(tokens.to_owned());
        for (model, saved, passed) in [
            (Some("opus"), Some("500k"), size("500000")),
            (None, Some("1m"), size("1000000")),
            (Some("opus"), Some("auto"), auto("opus")),
            // An id not in the table still names itself to Claude Code.
            (Some("opus[1m]"), Some("auto"), auto("opus[1m]")),
            // Too small for the saved size, and a name the table does not hold:
            // passing nothing would leave a size saved in Claude Code in force.
            (
                Some("claude-sonnet-4-6"),
                Some("1m"),
                auto("claude-sonnet-4-6"),
            ),
            (Some("opus"), Some("700k"), auto("opus")),
            // No model to set `auto` for.
            (None, Some("auto"), Limit::Nothing),
            (None, Some("700k"), Limit::Nothing),
        ] {
            let agent = AgentRecord {
                model: model.map(str::to_owned),
                compaction_limit: saved.map(str::to_owned),
                ..agent_with_session(Uuid::now_v7())
            };
            for own_mcp_server in [Some(OwnMcpServer::new(47821)), None] {
                let args = build_args(&BuildArgsInput {
                    own_mcp_server,
                    ..input(&agent, project.path(), home.path())
                });
                assert_eq!(limit_in(&args), passed, "{model:?} on {saved:?}: {args:?}");
            }
        }
    }

    #[test]
    fn the_auto_entry_and_the_deny_list_share_one_settings_object() {
        let own = OwnMcpServer::new(47821);
        let settings = |auto: Option<&str>| -> serde_json::Value {
            serde_json::from_str(&run_settings(Some(own), auto).unwrap()).unwrap()
        };
        let mut with_auto = settings(Some("opus"));
        let models = with_auto.as_object_mut().unwrap().remove("modelSettings");
        assert_eq!(
            models,
            Some(serde_json::json!({ "opus": { "autoCompactWindow": "auto" } }))
        );
        assert_eq!(with_auto, settings(None), "the deny list is unchanged");
    }

    #[test]
    fn maintenance_always_resumes_its_own_session_never_forks() {
        // A maintenance invocation must not materialize a fork as a side effect:
        // Claude's fork is a turn that needs a prompt, and neither of these has
        // one. An unmaterialized fork is the exact record shape that would
        // otherwise take the fork branch, so pin it here rather than trusting
        // call order.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let session_id = Uuid::now_v7();
        let parent_session = Uuid::now_v7();
        let agent = AgentRecord {
            forked_from_session: Some(parent_session),
            ..agent_with_session(session_id)
        };

        for invocation in [Invocation::Compact, Invocation::Context] {
            let args = build_args(&BuildArgsInput {
                invocation,
                ..input(&agent, project.path(), home.path())
            });

            assert!(!args.contains(&"--fork-session".to_owned()));
            assert!(
                !args.contains(&"--session-id".to_owned()),
                "a maintenance action can neither mint nor branch a session: {args:?}"
            );
            assert!(!args.contains(&parent_session.to_string()));
            let resume = flag_at(&args, "--resume");
            assert_eq!(args[resume + 1], session_id.to_string());
        }
    }

    #[tokio::test]
    async fn context_report_refuses_an_agent_with_no_session_file() {
        // Fail closed for the same reason `compact` does: letting the CLI
        // proceed would mint a fresh session whose entire contents are one
        // context report, or branch a fork as the side effect of a read.
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());
        let adapter = ClaudeCodeAdapter::with_binary_path("claude");

        let err = adapter
            .context_report(
                &agent,
                project.path(),
                Uuid::now_v7(),
                crate::DispatchOptions::default(),
            )
            .await;

        // `EventStream` is not `Debug`, so unwrap the error by hand.
        let Err(err) = err else {
            panic!("no session file — nothing to report on");
        };
        assert!(
            matches!(err, DispatchError::InvalidAgentState(_)),
            "expected InvalidAgentState, got {err:?}"
        );
    }

    #[tokio::test]
    async fn context_report_refuses_an_agent_with_no_session_locator() {
        let project = tempfile::TempDir::new().unwrap();
        let agent = AgentRecord {
            session_locator: None,
            ..agent_with_session(Uuid::now_v7())
        };
        let adapter = ClaudeCodeAdapter::with_binary_path("claude");

        let err = adapter
            .context_report(
                &agent,
                project.path(),
                Uuid::now_v7(),
                crate::DispatchOptions::default(),
            )
            .await;

        // `EventStream` is not `Debug`, so unwrap the error by hand.
        let Err(err) = err else {
            panic!("no locator — nothing to report on");
        };
        assert!(
            matches!(err, DispatchError::InvalidAgentState(_)),
            "expected InvalidAgentState, got {err:?}"
        );
    }

    #[tokio::test]
    async fn compact_refuses_an_agent_with_no_session_file() {
        // Fail closed rather than let the CLI mint a fresh session whose entire
        // contents are one failed compaction.
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());
        let adapter = ClaudeCodeAdapter::with_binary_path("claude");

        let err = adapter
            .compact(
                &agent,
                project.path(),
                Uuid::now_v7(),
                crate::DispatchOptions::default(),
            )
            .await;

        // `EventStream` is not `Debug`, so unwrap the error by hand.
        let Err(err) = err else {
            panic!("no session file — nothing to compact");
        };
        assert!(
            matches!(err, DispatchError::InvalidAgentState(_)),
            "expected InvalidAgentState, got {err:?}"
        );
    }

    #[tokio::test]
    async fn compact_refuses_an_agent_with_no_session_locator() {
        let project = tempfile::TempDir::new().unwrap();
        let agent = AgentRecord {
            session_locator: None,
            ..agent_with_session(Uuid::now_v7())
        };
        let adapter = ClaudeCodeAdapter::with_binary_path("claude");

        let err = adapter
            .compact(
                &agent,
                project.path(),
                Uuid::now_v7(),
                crate::DispatchOptions::default(),
            )
            .await;

        // `EventStream` is not `Debug`, so unwrap the error by hand.
        let Err(err) = err else {
            panic!("no locator — nothing to compact");
        };
        assert!(
            matches!(err, DispatchError::InvalidAgentState(_)),
            "expected InvalidAgentState, got {err:?}"
        );
    }

    /// Index of `flag` in `args`, asserting it appears exactly once.
    fn flag_at(args: &[String], flag: &str) -> usize {
        let hits: Vec<usize> = args
            .iter()
            .enumerate()
            .filter(|(_, a)| a.as_str() == flag)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(hits.len(), 1, "expected one {flag} in {args:?}");
        hits[0]
    }

    #[test]
    fn build_args_forks_from_the_parent_on_an_unmaterialized_forks_first_turn() {
        // The whole contract in one assertion set: resume the PARENT, land on
        // OUR id, and carry `--fork-session` (which claude requires whenever
        // `--session-id` accompanies `--resume`).
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let parent_session = Uuid::now_v7();
        let own_session = Uuid::now_v7();
        let mut agent = agent_with_session(own_session);
        agent.forked_from_session = Some(parent_session);

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert_eq!(
            args[flag_at(&args, "--resume") + 1],
            parent_session.to_string()
        );
        assert_eq!(
            args[flag_at(&args, "--session-id") + 1],
            own_session.to_string()
        );
        assert!(args.contains(&"--fork-session".to_owned()), "{args:?}");
        // Every flag must precede the end-of-options separator, or it lands as
        // a positional alongside the prompt.
        assert!(
            flag_at(&args, "--fork-session") < flag_at(&args, "--"),
            "{args:?}"
        );
    }

    #[test]
    fn the_usage_seed_is_read_from_the_session_the_argv_resumes() {
        // The seed must be the session the CLI will seed from, and the argv is
        // the one place that is true by construction: nothing on a first turn,
        // the agent's own session on an ordinary resume, the parent on a fork's
        // materializing turn (probed @ 2.1.280: a fork's first result is the
        // parent's saved total plus the fork's own turn).
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let own_session = Uuid::now_v7();
        let parent_session = Uuid::now_v7();

        let mut fork = agent_with_session(own_session);
        fork.forked_from_session = Some(parent_session);
        let first_fork_turn = build_args(&input(&fork, project.path(), home.path()));
        assert_eq!(
            resume_target(&first_fork_turn),
            ResumeTarget::Session(parent_session)
        );

        let plain = agent_with_session(own_session);
        let first_turn = build_args(&input(&plain, project.path(), home.path()));
        assert_eq!(resume_target(&first_turn), ResumeTarget::None);

        materialize_session(home.path(), project.path(), own_session);
        let resumed = build_args(&input(&plain, project.path(), home.path()));
        assert_eq!(resume_target(&resumed), ResumeTarget::Session(own_session));
    }

    #[test]
    fn a_prompt_naming_a_resume_flag_is_not_read_as_one() {
        // Everything after `--` is the prompt, whatever it says.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());
        let prompt = format!("--resume {}", Uuid::now_v7());
        let args = build_args(&BuildArgsInput {
            invocation: Invocation::Prompt(&prompt),
            ..input(&agent, project.path(), home.path())
        });
        assert_eq!(resume_target(&args), ResumeTarget::None, "{args:?}");
    }

    #[test]
    fn a_resume_flag_without_a_session_id_is_an_unidentified_target() {
        // Unreachable through `build_args`, which always writes a UUID; the
        // point is that "resumes something unidentifiable" must not read as
        // "resumes nothing" — the latter reports the result unreduced.
        let argv = |parts: &[&str]| parts.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
        for args in [
            argv(&["-p", "--resume", "not-a-uuid", "--", "hi"]),
            argv(&["-p", "--resume", "--", "hi"]),
            argv(&["-p", "--resume"]),
        ] {
            assert_eq!(resume_target(&args), ResumeTarget::Invalid, "{args:?}");
        }
    }

    #[test]
    fn build_args_resumes_own_session_once_a_fork_has_materialized() {
        // `forked_from_session` is never cleared, so "don't re-fork" rests
        // entirely on the file check. If this regressed, every turn after the
        // first would re-branch the parent — silently discarding the fork's own
        // history on each send.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let parent_session = Uuid::now_v7();
        let own_session = Uuid::now_v7();
        let mut agent = agent_with_session(own_session);
        agent.forked_from_session = Some(parent_session);
        materialize_session(home.path(), project.path(), own_session);

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert_eq!(
            args[flag_at(&args, "--resume") + 1],
            own_session.to_string()
        );
        assert!(!args.contains(&"--fork-session".to_owned()), "{args:?}");
        assert!(!args.contains(&"--session-id".to_owned()), "{args:?}");
        assert!(!args.contains(&parent_session.to_string()), "{args:?}");
    }

    #[test]
    fn build_args_retries_the_fork_when_the_first_dispatch_left_no_file() {
        // Self-healing: a first dispatch that died before claude created the
        // file is indistinguishable from never having dispatched, so the next
        // send forks again rather than resuming a session that doesn't exist.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let parent_session = Uuid::now_v7();
        let mut agent = agent_with_session(Uuid::now_v7());
        agent.forked_from_session = Some(parent_session);

        let first = build_args(&input(&agent, project.path(), home.path()));
        let retry = build_args(&input(&agent, project.path(), home.path()));

        assert_eq!(first, retry);
        assert!(retry.contains(&"--fork-session".to_owned()), "{retry:?}");
    }

    #[test]
    fn build_args_omits_fork_flags_for_a_non_forked_agent() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let session_id = Uuid::now_v7();
        let agent = agent_with_session(session_id);

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert!(!args.contains(&"--fork-session".to_owned()), "{args:?}");
        assert_eq!(
            args[flag_at(&args, "--session-id") + 1],
            session_id.to_string()
        );
        assert!(!args.contains(&"--resume".to_owned()), "{args:?}");
    }

    #[test]
    fn build_args_adds_the_filesystem_root_as_a_working_directory() {
        // Guards the out-of-cwd attachment path against Claude's bypass-immune
        // `permissions.blockReadsOutsideWorkingDirectories` fence (2.1.257).
        // The flag must precede the `--` separator or it lands as prompt text.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert_eq!(args[flag_at(&args, "--add-dir") + 1], "/", "{args:?}");
        assert!(
            flag_at(&args, "--add-dir") < flag_at(&args, "--"),
            "{args:?}"
        );
    }

    #[test]
    fn build_args_emits_no_add_dir_without_grants() {
        // The live suite's negative control depends on an empty grant list
        // producing no `--add-dir` at all — not a bare flag, not a default.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());

        let args = build_args(&BuildArgsInput {
            grants: &[],
            ..input(&agent, project.path(), home.path())
        });

        assert!(!args.contains(&"--add-dir".to_owned()), "{args:?}");
    }

    #[test]
    fn production_adapter_grants_the_root_and_the_seam_replaces_it() {
        assert_eq!(
            ClaudeCodeAdapter::new().working_directory_grants,
            root_grant()
        );
        let adapter = ClaudeCodeAdapter::new().with_working_directory_grants(Vec::new());
        assert!(adapter.working_directory_grants.is_empty());
    }

    #[test]
    fn build_args_carries_model_and_effort_on_the_fork_dispatch() {
        // The per-agent selection rides the fork turn like any other, and still
        // lands before the `--` separator.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let mut agent = agent_with_session(Uuid::now_v7());
        agent.forked_from_session = Some(Uuid::now_v7());
        agent.model = Some("opus".to_owned());
        agent.effort = Some("high".to_owned());

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert_eq!(args[flag_at(&args, "--model") + 1], "opus");
        assert_eq!(args[flag_at(&args, "--effort") + 1], "high");
        assert!(flag_at(&args, "--model") < flag_at(&args, "--"), "{args:?}");
    }

    #[test]
    fn build_args_ignores_fork_provenance_without_a_locator() {
        // Documents (not endorses) the arg-layer behavior: no session flags,
        // like any locator-less agent. The real boundary is `dispatch`, which
        // fails closed on this record shape before `build_args` ever runs —
        // see `dispatch_rejects_fork_provenance_without_a_locator`. If that
        // guard were removed, this degrade would let claude mint an untracked
        // session id.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let mut agent = agent_with_session(Uuid::now_v7());
        agent.session_locator = None;
        agent.forked_from_session = Some(Uuid::now_v7());

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert!(!args.contains(&"--fork-session".to_owned()), "{args:?}");
        assert!(!args.contains(&"--resume".to_owned()), "{args:?}");
        assert!(!args.contains(&"--session-id".to_owned()), "{args:?}");
    }

    /// Fail-closed contract for a corrupted registry record. Spawning without a
    /// session locator *succeeds* — claude mints its own id — so the turn looks
    /// fine and continuity dies silently on the next send. Both shapes (with and
    /// without fork provenance) produce that identical failure, so both are
    /// refused. The guard fires before binary resolution, so no real claude is
    /// needed.
    async fn assert_dispatch_refused(agent: &AgentRecord) {
        let project = tempfile::TempDir::new().unwrap();
        let result = ClaudeCodeAdapter::new()
            .dispatch(
                agent,
                project.path(),
                "hi",
                Uuid::now_v7(),
                crate::DispatchOptions::default(),
            )
            .await;

        // `expect_err` needs `Debug` on the Ok side, which the event stream
        // doesn't have — match instead.
        match result {
            Err(DispatchError::InvalidAgentState(msg)) => {
                assert!(msg.contains(&agent.id.to_string()), "got: {msg}");
            }
            Err(other) => panic!("expected InvalidAgentState, got: {other:?}"),
            Ok(_) => panic!("a locator-less Claude agent must not dispatch"),
        }
    }

    #[tokio::test]
    async fn dispatch_rejects_fork_provenance_without_a_locator() {
        let mut agent = agent_with_session(Uuid::now_v7());
        agent.session_locator = None;
        agent.forked_from_session = Some(Uuid::now_v7());
        assert_dispatch_refused(&agent).await;
    }

    #[tokio::test]
    async fn dispatch_rejects_a_claude_agent_with_no_locator() {
        // Same silent-failure class as the fork case above — provenance is not
        // what makes it dangerous, so the guard does not require it.
        let mut agent = agent_with_session(Uuid::now_v7());
        agent.session_locator = None;
        assert_dispatch_refused(&agent).await;
    }

    #[test]
    fn build_args_dash_leading_prompt_is_last_positional_after_separator() {
        // Regression: `claude -p` takes the prompt as a positional, so a prompt
        // beginning with `-`/`--` must trail a `--` separator or `claude` aborts
        // with `unknown option '- …'`.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());
        for prompt in ["- the left border is cut off", "--help"] {
            let args = build_args(&BuildArgsInput {
                invocation: Invocation::Prompt(prompt),
                ..input(&agent, project.path(), home.path())
            });
            assert_eq!(args.last(), Some(&prompt.to_owned()));
            assert_eq!(
                args[args.len() - 2],
                "--",
                "prompt is the last positional, preceded by `--`; got {args:?}"
            );
        }
    }

    #[test]
    fn build_args_prefixes_slash_leading_prompt_for_literal_model_dispatch() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());

        for (prompt, transported) in [
            ("/plugin", " /plugin"),
            ("/code-review", " /code-review"),
            (
                "/shanekercheval/path/to/something is missing",
                " /shanekercheval/path/to/something is missing",
            ),
        ] {
            let args = build_args(&BuildArgsInput {
                invocation: Invocation::Prompt(prompt),
                ..input(&agent, project.path(), home.path())
            });
            assert_eq!(args.last().map(String::as_str), Some(transported));
            assert_eq!(args[args.len() - 2], "--");
        }
    }

    #[test]
    fn build_args_preserves_non_slash_and_already_spaced_prompts() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());

        for prompt in ["plain message", " /plugin"] {
            let args = build_args(&BuildArgsInput {
                invocation: Invocation::Prompt(prompt),
                ..input(&agent, project.path(), home.path())
            });
            assert_eq!(args.last().map(String::as_str), Some(prompt));
        }
    }

    #[test]
    fn build_args_omits_session_flags_when_locator_absent() {
        // Defensive: Claude agents always pre-mint a locator, but `build_args`
        // is a pure function — a `None` locator must omit both session flags
        // rather than emit a flag with no id. Documents, not endorses: this
        // arg shape would let claude mint an untracked session, which is why
        // `dispatch` refuses the record outright before `build_args` runs
        // (see `dispatch_rejects_a_claude_agent_with_no_locator`).
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = AgentRecord {
            model: None,
            effort: None,
            model_choices: Vec::new(),
            effort_choices: Vec::new(),
            compaction_limit: None,
            forked_from_session: None,
            id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            name: "test".to_owned(),
            harness: HarnessKind::ClaudeCode,
            session_locator: None,
            created_at: chrono::Utc::now(),
        };

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert!(!args.contains(&"--session-id".to_owned()));
        assert!(!args.contains(&"--resume".to_owned()));
    }

    /// Index of `flag` immediately followed by `value` in an arg vec.
    fn flag_value_pos(args: &[String], flag: &str, value: &str) -> Option<usize> {
        args.windows(2).position(|w| w[0] == flag && w[1] == value)
    }

    #[test]
    fn build_args_states_chrome_in_both_directions() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());

        let on = build_args(&BuildArgsInput {
            chrome: true,
            ..input(&agent, project.path(), home.path())
        });
        assert!(on.contains(&"--chrome".to_owned()), "{on:?}");
        assert!(!on.contains(&"--no-chrome".to_owned()), "{on:?}");

        // Off must be *stated*, not omitted: silence would defer to Claude
        // Code's own persisted "Chrome by default" setting, letting an agent
        // hold browser tools while Switchboard's Settings says it doesn't.
        let off = build_args(&input(&agent, project.path(), home.path()));
        assert!(off.contains(&"--no-chrome".to_owned()), "{off:?}");
        assert!(!off.contains(&"--chrome".to_owned()), "{off:?}");
    }

    #[test]
    fn build_args_puts_chrome_before_the_separator() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());

        let args = build_args(&BuildArgsInput {
            chrome: true,
            ..input(&agent, project.path(), home.path())
        });

        let chrome = args.iter().position(|a| a == "--chrome").unwrap();
        let sep = args.iter().position(|a| a == "--").unwrap();
        assert!(
            chrome < sep,
            "--chrome after the separator lands as a positional alongside the prompt: {args:?}"
        );
    }

    #[test]
    fn build_args_denies_the_own_mcp_server_by_both_names_and_both_host_forms() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());

        let args = build_args(&BuildArgsInput {
            own_mcp_server: Some(OwnMcpServer::new(47822)),
            ..input(&agent, project.path(), home.path())
        });

        let settings = flag_at(&args, "--settings");
        let sep = args.iter().position(|a| a == "--").unwrap();
        assert!(
            settings < sep,
            "--settings after the separator lands as a positional alongside the prompt: {args:?}"
        );
        let parsed: serde_json::Value = serde_json::from_str(&args[settings + 1]).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({ "deniedMcpServers": [
                { "serverName": "switchboard" },
                { "serverName": "switchboard-chat" },
                { "serverUrl": "http://127.0.0.1:47822/*" },
                { "serverUrl": "http://localhost:47822/*" },
            ]})
        );
    }

    #[test]
    fn build_args_denies_the_own_mcp_server_on_first_turn_resume_and_fork() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let fresh = agent_with_session(Uuid::now_v7());
        let resumed = agent_with_session(Uuid::now_v7());
        if let Some(SessionLocator::Uuid(id)) = resumed.session_locator {
            materialize_session(home.path(), project.path(), id);
        }
        let fork = AgentRecord {
            forked_from_session: Some(Uuid::now_v7()),
            ..agent_with_session(Uuid::now_v7())
        };

        for (agent, arm) in [
            (&fresh, "--session-id"),
            (&resumed, "--resume"),
            (&fork, "--fork-session"),
        ] {
            let args = build_args(&input(agent, project.path(), home.path()));
            assert!(args.contains(&arm.to_owned()), "{arm}: {args:?}");
            assert_eq!(
                args.iter().filter(|arg| *arg == "--settings").count(),
                1,
                "{arm}: {args:?}"
            );
        }
    }

    #[test]
    fn build_args_passes_no_settings_without_an_own_server() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());

        let args = build_args(&BuildArgsInput {
            own_mcp_server: None,
            ..input(&agent, project.path(), home.path())
        });

        assert!(!args.contains(&"--settings".to_owned()), "{args:?}");
    }

    #[test]
    fn build_args_includes_model_and_effort_when_set() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let mut agent = agent_with_session(Uuid::now_v7());
        agent.model = Some("sonnet".to_owned());
        agent.effort = Some("high".to_owned());

        let args = build_args(&input(&agent, project.path(), home.path()));

        let model_pos = flag_value_pos(&args, "--model", "sonnet").expect("--model sonnet present");
        let effort_pos = flag_value_pos(&args, "--effort", "high").expect("--effort high present");
        // Both must precede the `--` separator, else they'd be parsed as
        // positionals alongside the prompt.
        let sep = args.iter().position(|a| a == "--").unwrap();
        assert!(model_pos < sep, "--model must precede `--`; got {args:?}");
        assert!(effort_pos < sep, "--effort must precede `--`; got {args:?}");
    }

    #[test]
    fn build_args_omits_model_and_effort_when_unset() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let agent = agent_with_session(Uuid::now_v7());

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert!(!args.contains(&"--model".to_owned()));
        assert!(!args.contains(&"--effort".to_owned()));
    }

    #[test]
    fn build_args_carries_model_and_effort_on_resume_path() {
        // The selection rides every turn, including resumes — same flags,
        // still before the `--` separator.
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        let session_id = Uuid::now_v7();
        let mut agent = agent_with_session(session_id);
        agent.model = Some("opus".to_owned());
        agent.effort = Some("max".to_owned());

        let canonical = project.path().canonicalize().unwrap();
        let encoded = encode_cwd(&canonical);
        let session_dir = home.path().join(".claude").join("projects").join(&encoded);
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join(format!("{session_id}.jsonl")), "").unwrap();

        let args = build_args(&input(&agent, project.path(), home.path()));

        assert!(
            args.contains(&"--resume".to_owned()),
            "resume path: {args:?}"
        );
        let sep = args.iter().position(|a| a == "--").unwrap();
        assert!(flag_value_pos(&args, "--model", "opus").unwrap() < sep);
        assert!(flag_value_pos(&args, "--effort", "max").unwrap() < sep);
    }

    #[test]
    fn encode_cwd_replaces_every_non_alphanumeric_character_with_a_dash() {
        // The dot/slash cases were verified by running `claude` in each cwd
        // shape and inspecting the directory it created under
        // `~/.claude/projects/` — see `docs/research/archive/claude-code-cli-observed.md`.
        // That archived probe predates the underscore/space/astral cases below
        // and records the rule as "`/` and `.`", which is now known to be
        // incomplete; `docs/harness-behavior.md` carries the corrected rule.

        // Switchboard's actual on-disk layout: `.switchboard/` dot-prefixed
        // component must produce `--switchboard` (double dash).
        assert_eq!(
            encode_cwd(Path::new("/Users/x/repo/.switchboard/projects/abc")),
            "-Users-x-repo--switchboard-projects-abc"
        );
        // No-dots baseline.
        assert_eq!(
            encode_cwd(Path::new("/Users/shanekercheval/repos/temp")),
            "-Users-shanekercheval-repos-temp"
        );
        // Mid-component dot (e.g., a username with a dot, or a package-style name).
        assert_eq!(
            encode_cwd(Path::new("/private/tmp/sw-probe/foo.bar/sub")),
            "-private-tmp-sw-probe-foo-bar-sub"
        );
        // Leading dot of a path component (hidden directory).
        assert_eq!(
            encode_cwd(Path::new("/private/tmp/sw-probe/.hidden/sub")),
            "-private-tmp-sw-probe--hidden-sub"
        );
        // Underscore — the case that stranded `switchboard-mcp_oauth` agents.
        // Dots and slashes are not special; every non-alphanumeric collapses.
        assert_eq!(
            encode_cwd(Path::new("/Users/x/switchboard-mcp_oauth")),
            "-Users-x-switchboard-mcp-oauth"
        );
        // Space, and several distinct separators adjacent in one component.
        assert_eq!(
            encode_cwd(Path::new("/Users/x/api copy")),
            "-Users-x-api-copy"
        );
        assert_eq!(encode_cwd(Path::new("/a-b/c.d_e f")), "-a-b-c-d-e-f");
        // An astral character is two UTF-16 code units, so it collapses to two
        // dashes — `.chars()` would produce one and miss the directory.
        assert_eq!(
            encode_cwd(Path::new("/Users/x/a\u{1F600}b")),
            "-Users-x-a--b"
        );
    }

    /// Expected values produced by running Claude Code's own `gw`/`bes`/`xdt`
    /// functions (lifted verbatim from the 2.1.226 bundle) in node, so this
    /// pins against the CLI's algorithm rather than against a restatement of
    /// our own. A path long enough to truncate is reachable in normal use: the
    /// `.switchboard/projects/<uuid>` cwd shape alone contributes 59 characters.
    #[test]
    fn encode_cwd_truncates_long_names_and_appends_the_cli_hash() {
        let long = format!("/Users/x/{}/proj_name", "verylongsegment".repeat(20));
        let encoded = encode_cwd(Path::new(&long));

        assert_eq!(
            encoded,
            "-Users-x-verylongsegmentverylongsegmentverylongsegmentverylongsegmentverylongsegmentverylongsegmentverylongsegmentverylongsegmentverylongsegmentverylongsegmentverylongsegmentverylongsegmentverylongseg-38h6iz"
        );
        assert_eq!(
            encoded.len(),
            MAX_ENCODED_LEN + 1 + "38h6iz".len(),
            "200 chars, a separator dash, then the base-36 hash"
        );
        // Short names are returned whole — the truncation branch must not fire.
        assert_eq!(encode_cwd(Path::new("/Users/x/repo")), "-Users-x-repo");
    }

    #[test]
    fn java_string_hash_matches_the_cli_for_edge_values() {
        // `Math.abs(xdt(""))` is 0, and `(0).toString(36)` is "0".
        assert_eq!(java_string_hash_base36(""), "0");
        assert_eq!(to_base36(0), "0");
        assert_eq!(to_base36(35), "z");
        assert_eq!(to_base36(36), "10");
        // i32::MIN has no positive counterpart; JS `Math.abs` yields 2147483648
        // because the result is a double. `unsigned_abs` must match, not panic
        // or wrap back to a negative.
        assert_eq!(to_base36(i32::MIN.unsigned_abs()), "zik0zk");
        // Multiple dots in one component (mixed leading + mid).
        assert_eq!(
            encode_cwd(Path::new("/private/tmp/sw-probe/foo/.bar.baz")),
            "-private-tmp-sw-probe-foo--bar-baz"
        );
        // Version-style component with several mid-dots.
        assert_eq!(
            encode_cwd(Path::new("/private/tmp/sw-probe/foo/version.1.2.3")),
            "-private-tmp-sw-probe-foo-version-1-2-3"
        );
    }

    #[test]
    fn session_exists_in_handles_dot_components_in_cwd() {
        // The cwd we spawn claude in is the user's bound working directory,
        // which can contain dots (hidden directories, dotted usernames like
        // `/Users/john.doe/...`, dotted middle components like
        // `my.app/src/`). The encoding rule `/` + `.` → `-` has to match
        // claude's actual rule, otherwise we look for the session file in
        // the wrong place, pass `--session-id` on the second turn, and
        // claude rejects with "Session ID already in use".
        let home = tempfile::TempDir::new().unwrap();
        let parent = tempfile::TempDir::new().unwrap();
        // A user-realistic working directory containing a dot-prefixed
        // component (hidden dir) plus a mid-component dot — both shapes
        // the encoding must handle.
        let cwd = parent.path().join(".config").join("my.app");
        std::fs::create_dir_all(&cwd).unwrap();
        let session_id = Uuid::now_v7();

        // Pre-create the session file at the path claude would write it to.
        let canonical = cwd.canonicalize().unwrap();
        let encoded = encode_cwd(&canonical);
        // Sanity: dot-prefixed and mid-dot components are both stripped.
        assert!(
            encoded.contains("--config-my-app"),
            "encoded path should strip both dots (got: {encoded})"
        );
        let session_dir = home.path().join(".claude").join("projects").join(&encoded);
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join(format!("{session_id}.jsonl")), "").unwrap();

        // Detection works through the dot-stripping encoding.
        assert!(session_exists_in(home.path(), &cwd, &session_id));

        // build_args therefore picks --resume on the second turn — not
        // --session-id, which would cause the "already in use" rejection.
        let agent = agent_with_session(session_id);
        let args = build_args(&input(&agent, &cwd, home.path()));
        assert!(
            args.contains(&"--resume".to_owned()),
            "expected --resume when session file exists, got: {args:?}"
        );
        assert!(
            !args.contains(&"--session-id".to_owned()),
            "must not pass --session-id when the session already exists"
        );
    }

    #[test]
    fn synthesized_truncation_carries_dedup_identity_when_present() {
        // A crash mid-turn must still tag its `Failed` TurnEnd with the dedup
        // identity (the first assistant message id seen before the crash) so it
        // collapses against the on-disk copy instead of rendering a duplicate.
        let stderr: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
        let turn_id = Uuid::now_v7();

        let with_id =
            synthesize_truncation_turn_end(turn_id, &stderr, Some("msg_first".to_owned()), None);
        match with_id {
            AdapterEvent::TurnEnd {
                outcome: TurnOutcome::Failed { .. },
                first_message_id,
                ..
            } => assert_eq!(first_message_id.as_deref(), Some("msg_first")),
            other => panic!("expected Failed TurnEnd, got {other:?}"),
        }

        // No assistant message before the crash → no identity (dedup falls back
        // to turn_id, as before).
        let without_id = synthesize_truncation_turn_end(turn_id, &stderr, None, None);
        match without_id {
            AdapterEvent::TurnEnd {
                first_message_id, ..
            } => assert_eq!(first_message_id, None),
            other => panic!("expected TurnEnd, got {other:?}"),
        }
    }

    #[test]
    fn probe_reports_missing_binary_for_absolute_path() {
        let adapter = ClaudeCodeAdapter::with_binary_path("/nonexistent/path/to/claude");
        assert!(matches!(
            adapter.probe(),
            Err(DispatchError::BinaryNotFound)
        ));
    }

    #[test]
    fn probe_reports_missing_binary_for_relative_name() {
        let adapter =
            ClaudeCodeAdapter::with_binary_path("this-binary-does-not-exist-on-PATH-xyz123");
        assert!(matches!(
            adapter.probe(),
            Err(DispatchError::BinaryNotFound)
        ));
    }
}
