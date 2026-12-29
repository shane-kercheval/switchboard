//! Codex adapter — spawns `codex exec --json` and maps the Codex stream-event
//! vocabulary to normalized events.
//!
//! Codex's stream vocabulary differs structurally from Claude Code's:
//! - No `envelope` wrapper around messages; events are flat top-level objects
//!   discriminated by `type`.
//! - Tool calls and text messages share an `item.started` / `item.completed`
//!   shape (Claude uses separate `assistant` / `user` envelopes for `tool_use`
//!   and `tool_result` blocks).
//! - Session id is captured from the first `thread.started` stream event, not
//!   pre-generated at agent registration. The captured `thread_id` (plus the
//!   local partition-date) is emitted as a `SessionLocatorCaptured` event and
//!   persisted by the dispatcher onto the agent's registry record
//!   (`SessionLocator::Codex`); on resume it's read back from that record.
//!
//! **Working folder.** Every run starts in the project's folder and passes
//! `-C .`, because since codex 0.172.0 a resume without `-C` runs in the folder
//! saved with the thread; `-C` is an option of `codex exec`, so on a resume it
//! goes before `resume` (`docs/harness-behavior.md` §3.15).
//!
//! **Prompt positional / leading dash.** Codex takes the prompt as a bare
//! positional. We pass it after a `--` end-of-options separator so a prompt
//! beginning with `-` (e.g. a markdown bullet) is not misparsed as a flag —
//! without it, clap aborts with `unexpected argument '- '` and the turn fails
//! before any model call (verified against codex-cli 0.136.0).

pub mod account_usage;
pub(crate) mod app_server;
pub(crate) mod compaction;
pub mod config;
pub(crate) mod facets;
pub mod fork;
pub(crate) mod inherited_history;
mod own_server;
pub use own_server::CodexConfigSources;
mod run_flags;
pub use run_flags::CodexRunFlags;
pub mod parser;
pub(crate) mod rollout_file;
pub mod session_file;
pub mod skills;
mod trust;
pub(crate) mod world_state;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{NaiveDate, Utc};
use switchboard_core::{AgentId, AgentRecord, SessionLocator};
use tokio::io::AsyncBufReadExt;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::sync::CancellationToken;

use crate::adapter::{DispatchError, EventStream, HarnessAdapter};
use crate::events::{AdapterEvent, FailureKind, TurnId, TurnOutcome, TurnUsage};
use crate::facets::ToolFacet;
use crate::model_list;

use parser::{CodexParserState, parse_line};
use session_file::{Enrichment, TokioSleeper};

/// Codex's session locator: the runtime `thread_id` plus the **local** date its
/// rollout file is partitioned under (`~/.codex/sessions/<YYYY>/<MM>/<DD>/`).
/// On resume it's read from the agent's `SessionLocator::Codex`; on the first
/// dispatch the `thread_id` is captured from `thread.started` and the date is
/// stamped once (never recomputed). Used for both `exec resume` and
/// post-terminal enrichment, and returned by [`fork::fork_codex_session`] for
/// the fork it creates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexLocator {
    pub thread_id: String,
    pub partition_date: NaiveDate,
}

impl From<CodexLocator> for SessionLocator {
    fn from(locator: CodexLocator) -> Self {
        SessionLocator::Codex {
            thread_id: locator.thread_id,
            partition_date: locator.partition_date,
        }
    }
}

/// Extract the Codex resume locator from an agent's registry record. `None` on
/// the first dispatch (no locator yet) — the adapter captures it from the
/// stream and emits it for the dispatcher to persist.
fn codex_locator(agent: &AgentRecord) -> Option<CodexLocator> {
    agent
        .session_locator
        .as_ref()
        .and_then(SessionLocator::as_codex)
        .map(|(thread_id, partition_date)| CodexLocator {
            thread_id: thread_id.to_owned(),
            partition_date,
        })
}

/// Adapter for Codex (`codex exec --json`). Spawns a `codex` subprocess and
/// maps the stream-event output to `AdapterEvent`s. Session continuity is
/// captured from the first `thread.started` stream event and emitted as a
/// `SessionLocatorCaptured` event the dispatcher persists to the agent's
/// registry record; on resume the locator is read back from that record.
///
/// For testing, construct with `with_binary_path(path)` pointing to the
/// `fake_codex` fixture binary — the adapter's behaviour is identical;
/// only the binary changes.
pub struct CodexAdapter {
    codex_binary_path: PathBuf,
    /// Optional override for the user's home directory. Used by tests to
    /// stage temp directories without mutating process-wide `$HOME`. In
    /// production this is `None` and the adapter resolves `$HOME` at
    /// dispatch time (the same pattern as `ClaudeCodeAdapter::home`).
    home_dir_override: Option<PathBuf>,
    /// Where the own-server lookup finds Codex's config files.
    config_sources: CodexConfigSources,
    /// How long a compaction's server has to answer its three requests.
    /// [`compaction::COMPACTION_STARTUP_TIMEOUT`] in production; tests shorten
    /// it to exercise the timeout without a thirty-second test.
    compaction_startup_bound: Duration,
}

impl CodexAdapter {
    /// Production constructor. Uses `codex` from PATH; reads `$HOME` at
    /// dispatch time for session-file + config lookups.
    #[must_use]
    pub fn new() -> Self {
        Self {
            codex_binary_path: PathBuf::from("codex"),
            home_dir_override: None,
            config_sources: CodexConfigSources::from_env(),
            compaction_startup_bound: compaction::COMPACTION_STARTUP_TIMEOUT,
        }
    }

    /// Override the binary path — used by tests to inject the `fake_codex` fixture binary.
    pub fn with_binary_path(path: impl Into<PathBuf>) -> Self {
        Self {
            codex_binary_path: path.into(),
            home_dir_override: None,
            config_sources: CodexConfigSources::from_env(),
            compaction_startup_bound: compaction::COMPACTION_STARTUP_TIMEOUT,
        }
    }

    /// Override both the binary path and the home directory — used by
    /// fixture-driven adapter tests that stage a `TempDir` as `home_dir`
    /// so they can write into `<home>/.codex/sessions/...` without touching
    /// the developer's real `~/.codex/`. The staged home stands in for the
    /// machine's config too: the own-server lookup reads
    /// `<home>/etc/codex/config.toml` as the system file and ignores
    /// `CODEX_HOME`.
    pub fn with_binary_and_home(
        binary_path: impl Into<PathBuf>,
        home_dir: impl Into<PathBuf>,
    ) -> Self {
        let home_dir = home_dir.into();
        Self {
            codex_binary_path: binary_path.into(),
            config_sources: CodexConfigSources {
                system_file: home_dir.join("etc/codex/config.toml"),
                codex_home: None,
            },
            home_dir_override: Some(home_dir),
            compaction_startup_bound: compaction::COMPACTION_STARTUP_TIMEOUT,
        }
    }

    /// Override how long a compaction's server has to answer its requests —
    /// used by tests of the startup timeout.
    #[must_use]
    pub fn with_compaction_startup_bound(mut self, bound: Duration) -> Self {
        self.compaction_startup_bound = bound;
        self
    }
}

/// `codex --version` for each program path `codex` has resolved to in this
/// process and each folder it was read in (`None`: this process's folder).
type VersionSlots = Mutex<HashMap<(PathBuf, Option<PathBuf>), Arc<VersionSlot>>>;

/// One program path and folder's version. `version` is filled once; `None`
/// records a read that reported no version. `reading` is held for the whole
/// read, so concurrent lookups of the slot share one `codex --version`.
#[derive(Default)]
struct VersionSlot {
    reading: Mutex<()>,
    version: OnceLock<Option<String>>,
}

static VERSIONS: LazyLock<VersionSlots> = LazyLock::new(VersionSlots::default);

/// The version of the Codex at `binary`, a path from
/// [`crate::subprocess::resolve_binary`], as a run in `cwd` sees it: a version
/// manager's shim, such as mise's, can launch a different Codex in each
/// folder. Read once per path and folder for the life of the process, so a
/// Codex replaced at the same path takes effect on `--trust` after a restart.
/// The first read runs `codex --version` and waits up to its timeout, so an
/// async caller runs this on a blocking thread.
#[must_use]
pub fn codex_version(binary: &Path, cwd: &Path) -> Option<String> {
    version_at(&VERSIONS, binary, Some(cwd))
}

/// [`codex_version`] for an async caller.
async fn version_off_async_thread(binary: &Path, cwd: &Path) -> Option<String> {
    let binary = binary.to_owned();
    let cwd = cwd.to_owned();
    tokio::task::spawn_blocking(move || codex_version(&binary, &cwd))
        .await
        .ok()
        .flatten()
}

/// [`codex_version`] against `slots`. The map's lock is released before the
/// read, so a slow read of one slot doesn't hold up a lookup of another, and a
/// lookup of a slot being read waits for that read. Only a `codex --version`
/// that ran is cached, as unreadable when it reported no version. One that
/// couldn't start, because the folder or the program is missing, leaves the slot
/// empty, so the next lookup reads again: one failed spawn per turn, before a
/// turn that fails anyway.
fn version_at(slots: &VersionSlots, binary: &Path, cwd: Option<&Path>) -> Option<String> {
    let slot = Arc::clone(
        slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry((binary.to_owned(), cwd.map(Path::to_owned)))
            .or_default(),
    );
    if let Some(version) = slot.version.get() {
        return version.clone();
    }
    let _reading = slot.reading.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(version) = slot.version.get() {
        return version.clone();
    }
    let line = crate::subprocess::fetch_version_in(binary, cwd).ok()?;
    slot.version
        .get_or_init(|| {
            line.as_deref()
                .and_then(crate::subprocess::parse_cli_version)
        })
        .clone()
}

impl Default for CodexAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HarnessAdapter for CodexAdapter {
    fn probe(&self) -> Result<(), DispatchError> {
        crate::subprocess::probe_binary(&self.codex_binary_path)
    }

    /// Read in Switchboard's own folder; a run reads its own with
    /// [`codex_version`].
    fn version(&self) -> Option<String> {
        let binary = crate::subprocess::resolve_binary(&self.codex_binary_path).ok()?;
        version_at(&VERSIONS, &binary, None)
    }

    async fn dispatch(
        &self,
        agent: &AgentRecord,
        cwd: &Path,
        prompt: &str,
        turn_id: TurnId,
        options: crate::DispatchOptions,
    ) -> Result<EventStream, DispatchError> {
        let binary = crate::subprocess::resolve_binary(&self.codex_binary_path)?;
        // Resume locator: the `thread_id` + partition-date captured on a prior
        // dispatch, now carried on the agent's registry record (`session_locator`)
        // and passed in as dispatch input — like Claude. `None` is the
        // first-dispatch case; the adapter captures it from the stream below.
        let prior = codex_locator(agent);
        let home_dir = resolve_home_dir(self.home_dir_override.as_deref());
        let version = version_off_async_thread(&binary, cwd).await;
        let flags = CodexRunFlags::for_run(
            &self.config_sources,
            &home_dir,
            cwd,
            options.own_mcp_server,
            version.as_deref(),
        );
        let args = build_args(
            agent,
            prompt,
            prior.as_ref().map(|l| l.thread_id.as_str()),
            &flags.own_server_overrides,
            flags.trust,
        );

        let mut command = tokio::process::Command::new(&binary);
        command
            .args(&args)
            .current_dir(cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Null stdin: we never write to it, and an open stdin can stall a
            // harness on an interactive read or a pipe-full deadlock.
            .stdin(Stdio::null())
            .kill_on_drop(true);
        crate::subprocess::apply_path_env(&mut command);
        #[cfg(unix)]
        command.process_group(0);
        // The cancel path's identity-recovery freshness anchor. Captured
        // BEFORE the spawn — the guard's invariant is "Codex writes this
        // turn's `task_started` after our spawn", so anchoring any later
        // (e.g. at `run_producer` entry, behind task scheduling) would compare
        // against an instant after the event the invariant rests on. Raw
        // instant; the millisecond flooring lives in `tail_turn_is_fresh`
        // so the comparison subtlety is unit-testable in one place.
        let dispatched_at = Utc::now();
        let mut child = command
            .spawn()
            .map_err(|e| crate::subprocess::map_spawn_error(e, cwd))?;

        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let agent_id = agent.id;

        // SessionMeta-emission gate: normally first-dispatch-of-an-agent
        // (no prior locator). The attach flow writes the locator onto the
        // record at attach time, so without this override the first
        // post-attach dispatch would be misclassified as a resume and
        // SessionMeta would never fire for the attached agent's sidebar.
        // Caller signals "treat this as first turn" via DispatchOptions.

        tokio::spawn(run_producer(
            child,
            stdout,
            stderr,
            tx,
            turn_id,
            agent_id,
            prior,
            home_dir,
            cwd.to_owned(),
            options.cancel_token,
            dispatched_at,
        ));

        Ok(Box::pin(UnboundedReceiverStream::new(rx)))
    }

    /// Compact this agent's Codex conversation through a short-lived `codex
    /// app-server` (see [`compaction`]), with the agent's model, effort and
    /// the permissions its turns run with.
    ///
    /// Fails closed when the agent has no locator or no rollout, as Claude
    /// Code's compaction does: a compaction is never a session's first
    /// dispatch, and Codex itself would only answer `thread not found`.
    ///
    /// The stream carries `Liveness` while the compaction runs and ends in one
    /// `TurnEnd` with no usage, or with no terminal when cancelled.
    async fn compact(
        &self,
        agent: &AgentRecord,
        cwd: &Path,
        turn_id: TurnId,
        options: crate::DispatchOptions,
    ) -> Result<EventStream, DispatchError> {
        let Some(locator) = codex_locator(agent) else {
            return Err(DispatchError::InvalidAgentState(format!(
                "Codex agent {} has no session locator — there is no conversation to compact",
                agent.id
            )));
        };
        let home_dir = resolve_home_dir(self.home_dir_override.as_deref());
        if session_file::locate_session_file(&home_dir, locator.partition_date, &locator.thread_id)
            .is_none()
        {
            return Err(DispatchError::InvalidAgentState(format!(
                "Codex agent {} has no session file yet — there is no conversation to compact",
                agent.id
            )));
        }
        // Anchored before the binary lookup and the spawn, so the bound covers
        // everything up to the three replies.
        let startup_deadline = tokio::time::Instant::now() + self.compaction_startup_bound;
        let binary = crate::subprocess::resolve_binary(&self.codex_binary_path)?;
        let overrides = run_flags::own_server_overrides(
            &self.config_sources,
            &home_dir,
            cwd,
            options.own_mcp_server,
        );
        let server = app_server::AppServer::spawn(&binary, Some(cwd), &overrides)
            .map_err(|e| crate::subprocess::map_spawn_error(e, cwd))?;
        let requests = compaction::requests(&compaction::CompactionTarget {
            thread_id: &locator.thread_id,
            cwd,
            model: agent.model.as_deref(),
            effort: agent.effort.as_deref(),
            context_window: context_window_override(agent),
        });

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(compaction::run(
            server,
            requests,
            locator.thread_id,
            turn_id,
            tx,
            options.cancel_token,
            startup_deadline,
            self.compaction_startup_bound,
        ));
        Ok(Box::pin(UnboundedReceiverStream::new(rx)))
    }
}

/// Resolve the home directory for session-file / config lookups. If the
/// adapter was constructed with an override (test path), use that
/// unconditionally; otherwise read `$HOME`. Returns an empty `PathBuf` if
/// `$HOME` is unset — `locate_session_file` and the config loaders both
/// degrade to empty/None on missing/unreadable inputs.
fn resolve_home_dir(override_path: Option<&Path>) -> PathBuf {
    if let Some(path) = override_path {
        return path.to_owned();
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Build the args for `codex exec [resume <id>]`. Both forms pass `-C .` (see
/// the module docs for why and where). Positionals (session id, prompt) follow
/// a `--` end-of-options separator so a prompt beginning with `-` is not
/// misparsed as a flag (verified against codex-cli 0.136.0). `overrides` are
/// `-c` pairs, placed with the other flags before the separator.
///
/// `trust` adds `--trust`, from [`CodexRunFlags::for_run`].
fn build_args(
    agent: &AgentRecord,
    prompt: &str,
    resume_thread_id: Option<&str>,
    overrides: &[String],
    trust: bool,
) -> Vec<String> {
    if let Some(thread_id) = resume_thread_id {
        // `-C` after `resume` is refused, and without it codex 0.172.0+ runs
        // the turn in the thread's saved folder.
        let mut args = vec![
            "exec".to_owned(),
            "-C".to_owned(),
            ".".to_owned(),
            "resume".to_owned(),
            "--json".to_owned(),
            "--skip-git-repo-check".to_owned(),
            "--dangerously-bypass-approvals-and-sandbox".to_owned(),
        ];
        push_trust_flag(&mut args, trust);
        push_selection_flags(&mut args, agent.model.as_deref(), agent.effort.as_deref());
        push_window_flag(&mut args, agent);
        args.extend_from_slice(overrides);
        // End-of-options separator so the positionals (session id and,
        // critically, the prompt) are never parsed as flags. Without it a
        // prompt beginning with `-` (e.g. a markdown bullet) makes clap
        // abort with `unexpected argument '- '`. Verified against codex 0.136.0.
        args.push("--".to_owned());
        args.push(thread_id.to_owned());
        args.push(prompt.to_owned());
        args
    } else {
        let mut args = vec![
            "exec".to_owned(),
            "--json".to_owned(),
            "--skip-git-repo-check".to_owned(),
            "--dangerously-bypass-approvals-and-sandbox".to_owned(),
        ];
        push_trust_flag(&mut args, trust);
        // "." is the child's working folder, which `Command::current_dir`
        // sets to the project's folder.
        args.extend(["-C".to_owned(), ".".to_owned()]);
        push_selection_flags(&mut args, agent.model.as_deref(), agent.effort.as_deref());
        push_window_flag(&mut args, agent);
        args.extend_from_slice(overrides);
        // End-of-options separator (see the resume branch) — guards the
        // prompt positional against a leading `-`.
        args.push("--".to_owned());
        args.push(prompt.to_owned());
        args
    }
}

/// Append `--trust` when `trust` is set. It saves trust for the folder in the
/// user's Codex config when the folder has no saved decision, so the folder's
/// `.codex/config.toml` loads; since 0.169.0 Codex skips that file in a folder
/// that isn't trusted. Valid on `exec`, `exec resume` and `exec fork`.
fn push_trust_flag(args: &mut Vec<String>, trust: bool) {
    if trust {
        args.push("--trust".to_owned());
    }
}

/// Append the per-agent model/effort selection flags (sent every turn when set;
/// unset → Codex default). Both are valid on `exec` and `exec resume`, and both
/// must precede the `--` separator so they parse as flags, not positionals.
/// Codex has no dedicated effort flag — the reasoning level is a config override
/// (`-c model_reasoning_effort=<level>`), recorded per turn in `turn_context`.
fn push_selection_flags(args: &mut Vec<String>, model: Option<&str>, effort: Option<&str>) {
    if let Some(model) = model {
        args.push("-m".to_owned());
        args.push(model.to_owned());
    }
    if let Some(effort) = effort {
        args.push("-c".to_owned());
        args.push(format!("model_reasoning_effort={effort}"));
    }
}

/// The raw context window to run `agent` with, or `None` for Codex's own
/// default. Codex has no separate compaction limit: it compacts near the end of
/// its window, so the agent's limit sets the window.
fn context_window_override(agent: &AgentRecord) -> Option<u32> {
    model_list::compaction_size_in_effect(agent)?.model_context_window
}

/// Append the agent's window. Codex keeps none with a thread, so every turn
/// passes it. Not part of [`push_selection_flags`], which a fork uses too: a
/// fork calls no model, and its first turn passes the window.
fn push_window_flag(args: &mut Vec<String>, agent: &AgentRecord) {
    if let Some(window) = context_window_override(agent) {
        args.push("-c".to_owned());
        args.push(format!("model_context_window={window}"));
    }
}

// Parallel to `ClaudeCodeAdapter::run_producer` (which sits just under the
// `too_many_lines` threshold). The Codex variant adds locator-capture
// emission, EOF synthesis that consumes the buffered stdout error, and post-terminal
// session-file enrichment. Splitting further would fragment the per-line
// control flow without improving readability.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn run_producer(
    mut child: tokio::process::Child,
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
    tx: tokio::sync::mpsc::UnboundedSender<AdapterEvent>,
    turn_id: TurnId,
    agent_id: AgentId,
    prior: Option<CodexLocator>,
    home_dir: PathBuf,
    cwd: PathBuf,
    cancel_token: CancellationToken,
    dispatched_at: chrono::DateTime<Utc>,
) {
    let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::with_capacity(
        crate::subprocess::STDERR_TAIL_CAPACITY,
    )));
    // Set as each line arrives, because the bounded tail can drop early lines.
    let signed_out = Arc::new(AtomicBool::new(false));
    let stderr_task = tokio::spawn(crate::subprocess::drain_stderr_with_observer(
        stderr,
        agent_id,
        turn_id,
        Arc::clone(&stderr_tail),
        "codex",
        {
            let signed_out = Arc::clone(&signed_out);
            move |line: &str| {
                if parser::is_codex_signed_out_line(line) {
                    signed_out.store(true, AtomicOrdering::Relaxed);
                }
            }
        },
    ));

    let mut terminal_seen = false;
    let mut terminal_was_completed = false;
    // Set when cancellation fires: kill the group and end the stream with NO
    // terminal event. Codex is the load-bearing case for token-driven (not
    // exit-code/terminal-event-driven) cancellation — it exits 0 on SIGTERM
    // and emits no terminal event, so only the dispatcher's synthesized
    // `Cancelled` (from the fired token) is authoritative.
    let mut cancelled = false;
    let mut state = CodexParserState::default();
    // The locator captured from the first `thread.started` of a first dispatch
    // (None on resume — `prior` already holds it). Once set, later
    // thread.started events are ignored (defensive — Codex emits one per
    // dispatch). Drives post-terminal enrichment when `prior` is absent.
    let mut captured: Option<CodexLocator> = None;
    // Set on any error path that ends the producer loop with the subprocess
    // still potentially running. The child is then killed before awaiting
    // `stderr_task` / `child.wait()` so the stream closes promptly and the
    // dispatcher's `AgentIdleGuard` releases at terminal time, not whenever
    // codex eventually decides to exit on its own.
    let mut force_kill_child = false;
    // The turn's live `file_change` tool ids + their path sets, in emission
    // order. At terminal these are zipped with the enrichment read's
    // content-bearing patch facets (same order — both follow the turn's
    // record order) to emit `ToolFacetUpdated`; the path-set match is the
    // guard against a zip misalignment upgrading the wrong row.
    let mut live_edit_calls: Vec<(String, Vec<String>)> = Vec::new();

    let mut lines = tokio::io::BufReader::new(stdout).lines();

    'lines: loop {
        // `select!` over the read AND the cancellation token so a parked read
        // still notices a cancel. Codex's two-process tree dies via `killpg`.
        let line = tokio::select! {
            line = lines.next_line() => line,
            () = cancel_token.cancelled() => {
                cancelled = true;
                break 'lines;
            }
        };
        match line {
            Ok(Some(line)) => {
                let outcome = parse_line(&line, turn_id, &mut state);

                // Corrupt thread.started on a **first** dispatch — fail-loud
                // rather than silently creating an unresumable agent. We need a
                // valid thread_id to capture the locator; missing/non-string is
                // an upstream contract violation. On a resume the locator is
                // already on the record, so a corrupt thread.started is harmless
                // and ignored.
                if prior.is_none() && state.corrupt_thread_started {
                    let _ = tx.send(AdapterEvent::TurnEnd {
                        turn_id,
                        context_window_source: None,
                        stable_message_id: None,
                        first_message_id: None,
                        spend: None,
                        model: None,
                        effort: None,
                        outcome: TurnOutcome::Failed {
                            kind: FailureKind::AdapterFailure,
                            message: "Codex thread.started event missing or non-string thread_id — cannot capture session locator; resume would fail"
                                .to_owned(),
                        },
                        ended_at: Utc::now(),
                        usage: None,
                    });
                    terminal_seen = true;
                    force_kill_child = true;
                    break 'lines;
                }

                // First-dispatch capture: stamp the partition-date once (local
                // date — Codex partitions rollout files by local date and never
                // re-partitions on resume) and emit the locator for the
                // dispatcher to persist (load-bearing; a persist failure fails
                // the turn there). On resume `prior` is set, so we never capture.
                if prior.is_none()
                    && captured.is_none()
                    && let Some(thread_id) = state.pending_thread_id.take()
                {
                    let locator = CodexLocator {
                        thread_id,
                        partition_date: chrono::Local::now().date_naive(),
                    };
                    let _ = tx.send(AdapterEvent::SessionLocatorCaptured {
                        locator: SessionLocator::Codex {
                            thread_id: locator.thread_id.clone(),
                            partition_date: locator.partition_date,
                        },
                    });
                    captured = Some(locator);
                }

                let events = match outcome {
                    crate::parser::ParseOutcome::Event(event) => vec![event],
                    crate::parser::ParseOutcome::Events(events) => events,
                    crate::parser::ParseOutcome::Skip => continue,
                    crate::parser::ParseOutcome::Error(msg) => {
                        let _ = tx.send(AdapterEvent::TurnEnd {
                            turn_id,
                            outcome: TurnOutcome::Failed {
                                kind: FailureKind::AdapterFailure,
                                message: format!("malformed JSON from harness: {msg}"),
                            },
                            ended_at: Utc::now(),
                            usage: None,
                            context_window_source: None,
                            stable_message_id: None,
                            first_message_id: None,
                            spend: None,
                            model: None,
                            effort: None,
                        });
                        terminal_seen = true;
                        force_kill_child = true;
                        break 'lines;
                    }
                };
                for event in events {
                    match event {
                        AdapterEvent::TurnEnd {
                            turn_id: ev_turn_id,
                            outcome,
                            ended_at,
                            usage,
                            ..
                        } => {
                            terminal_seen = true;
                            // A first dispatch that *completes* without ever
                            // capturing a locator (the stream omitted
                            // thread.started) would leave the agent unresumable:
                            // the next dispatch starts a fresh session and
                            // silently loses context. Fail loud instead —
                            // mirroring the corrupt-thread.started guard above
                            // and Antigravity's unresumable path. A *failed*
                            // first turn has nothing to resume, so only
                            // Completed is converted.
                            if prior.is_none()
                                && captured.is_none()
                                && matches!(outcome, TurnOutcome::Completed)
                            {
                                let _ = tx.send(AdapterEvent::TurnEnd {
                                    turn_id: ev_turn_id,
                                    outcome: TurnOutcome::Failed {
                                        kind: FailureKind::AdapterFailure,
                                        message: "Codex completed a first turn without a thread.started event — no session locator captured; resume would lose context"
                                            .to_owned(),
                                    },
                                    ended_at,
                                    usage: None,
                                    context_window_source: None,
                                    stable_message_id: None,
                                    first_message_id: None,
                                    spend: None,
                                    model: None,
                                    effort: None,
                                });
                                force_kill_child = true;
                                break 'lines;
                            }
                            if matches!(outcome, TurnOutcome::Completed) {
                                terminal_was_completed = true;
                            }
                            // Enrichment locates the rollout file from the
                            // effective locator: the resume locator (`prior`) or
                            // the one just captured this dispatch.
                            let locator = prior.as_ref().or(captured.as_ref());
                            emit_terminal_with_enrichment(
                                &tx,
                                locator,
                                &home_dir,
                                &cwd,
                                agent_id,
                                ev_turn_id,
                                outcome,
                                ended_at,
                                usage,
                                &live_edit_calls,
                            )
                            .await;
                        }
                        other => {
                            if let AdapterEvent::ToolStarted {
                                tool_use_id,
                                name,
                                facet: ToolFacet::Edit { files },
                                ..
                            } = &other
                                && name == "file_change"
                            {
                                live_edit_calls.push((
                                    tool_use_id.clone(),
                                    files.iter().map(|f| f.path.clone()).collect(),
                                ));
                            }
                            let _ = tx.send(other);
                        }
                    }
                }
                if terminal_seen {
                    break 'lines;
                }
            }
            Ok(None) => break, // stdout EOF — child has closed stdout; natural shutdown.
            Err(e) => {
                let _ = tx.send(AdapterEvent::TurnEnd {
                    turn_id,
                    outcome: TurnOutcome::Failed {
                        kind: FailureKind::AdapterFailure,
                        message: format!("stdout read error: {e}"),
                    },
                    ended_at: Utc::now(),
                    usage: None,
                    context_window_source: None,
                    stable_message_id: None,
                    first_message_id: None,
                    spend: None,
                    model: None,
                    effort: None,
                });
                terminal_seen = true;
                force_kill_child = true;
                break;
            }
        }
    }

    if cancelled {
        // Cancellation path: kill the (two-process) group and end the stream
        // with NO terminal event — the dispatcher synthesizes `Cancelled`.
        // Kill before awaiting the stderr drain (a parked subprocess holds
        // stderr open) and skip the truncation synthesis + exit reconciliation
        // (Codex exits 0 on SIGTERM, so neither would be meaningful here).
        crate::subprocess::terminate_then_kill(&mut child).await;
        let _ = stderr_task.await;
        // Codex never surfaces its durable per-turn id in the exec stream —
        // the normal path recovers it from the session file at post-terminal
        // enrichment, which cancellation skips. Without this, every cancelled
        // turn permanently lacks a `TurnLink` and its on-disk partial content
        // correlates only by the merge's text-matching fallback. So read the
        // (now-stable — the process is dead) rollout file here and surface the
        // key as `TurnIdentity`; the dispatcher journals the link from it
        // before synthesizing `Cancelled` (its drain still runs — the
        // synthesized terminal comes only after this stream closes).
        //
        // **Freshness guard (load-bearing on resume).** The file's resident
        // `current_turn_id` belongs to whatever turn last wrote `turn_context`.
        // On a resumed session cancelled before THIS turn's `task_started`
        // flushed (~the first second), that is the *previous* dispatch — and
        // journaling its key against this send would conflict with the
        // previous turn's own link, poisoning the key in the merge and
        // permanently destroying a good link. So the key is trusted only when
        // the tail turn provably started at or after this dispatch
        // (`task_started` timestamp vs the pre-spawn `dispatched_at` anchor).
        // Same-machine wall-clock ordering is the same assumption the merge's
        // dispatch-window guards already rest on; the accepted residual is a
        // backward clock step larger than the gap since the previous turn —
        // whose worst case is the bounded poison path, never a mis-group. A
        // false reject (or a cancel before `turn_context` landed) yields no
        // key and no event — the shipped text-matching fallback covers it.
        //
        // Latency: this parse runs on the interactive cancel path, delaying
        // the synthesized `Cancelled` by a full rollout parse (the same cost
        // the normal terminal already pays) plus up to 400ms of locate
        // retries; the synchronous parse also occupies a Tokio worker for its
        // duration (pre-existing on normal completion). Accepted as
        // imperceptible today; `spawn_blocking` is the remedy if cancel
        // feedback ever becomes user-visibly slow.
        let locator = prior.as_ref().or(captured.as_ref());
        if let Some(loc) = locator {
            let enrichment = session_file::load_with_retry(
                &home_dir,
                loc.partition_date,
                &loc.thread_id,
                &TokioSleeper,
            )
            .await;
            if let Some(key) = enrichment.current_turn_id {
                if enrichment.current_turn_started_at.is_none() {
                    // Breadcrumb, placed at the one consumer of the freshness
                    // proof (never in the parser, which runs on every
                    // enrichment read where freshness is unconsulted): a key
                    // exists, so a recovery was otherwise possible, but the
                    // tail `task_started` carried no parseable timestamp. No
                    // legitimate trigger in valid data — Codex stamps every
                    // record — so a firing means the format moved and
                    // cancel-path identity recovery is silently disabled.
                    tracing::warn!(
                        agent_id = %agent_id,
                        %turn_id,
                        "Codex cancel-path identity recovery: tail task_started has no parseable timestamp — cannot prove turn freshness; no link for this cancelled turn"
                    );
                } else if tail_turn_is_fresh(enrichment.current_turn_started_at, dispatched_at) {
                    let _ = tx.send(AdapterEvent::TurnIdentity {
                        turn_id,
                        message_id: key,
                    });
                }
            }
        }
        return;
    }

    if force_kill_child {
        crate::subprocess::terminate_then_kill(&mut child).await;
    }

    let _ = stderr_task.await;

    // Synthesize terminal event if the stream ended without one. Consumes
    // the buffered stdout-error from `state.last_error` (the most recent
    // `{type: "error"}` JSON payload, e.g., a "Reconnecting... 5/5" retry
    // line) as the primary diagnostic source; stderr tail is added as
    // secondary context.
    if !terminal_seen {
        let _ = tx.send(synthesize_truncation_turn_end(
            turn_id,
            &stderr_tail,
            state.last_error.take(),
            signed_out.load(AtomicOrdering::Relaxed),
        ));
    }

    match child.wait().await {
        Ok(status) if !status.success() && terminal_was_completed => {
            tracing::warn!(
                %turn_id,
                agent_id = %agent_id,
                exit_code = ?status.code(),
                "codex emitted turn.completed but subprocess exited non-zero — log-only (Codex exits 0 even on SIGTERM)"
            );
        }
        Err(e) => {
            tracing::warn!(
                %turn_id,
                agent_id = %agent_id,
                error = %e,
                "failed to wait on codex subprocess"
            );
        }
        _ => {}
    }
}

/// Re-type a failed outcome from the rollout's own classification of the turn.
///
/// The stream's `turn.failed` carries only prose, so the parser can type a
/// failure only where the text is unmistakable (auth). The rollout's
/// `task_complete.error.codex_error_info` is Codex's enum for the same
/// failure, read from the same enrichment pass that fills everything else —
/// so this is where a quota rejection becomes `UsageLimit` rather than a
/// generic `HarnessError` that reads "You've hit your usage limit" only to a
/// human. The message is kept verbatim: it carries the reset time and the
/// credits link, which is what the user acts on.
///
/// Only a `HarnessError` is re-typed. An `AdapterFailure` is ours, not the
/// harness's, and an `AuthFailure` was already typed from a stronger signal;
/// neither should be overwritten by a file that may describe a different
/// turn (the no-locator path, a flush race). `Completed` and `Cancelled` pass
/// through untouched.
///
/// **The match is deliberately narrow.** `CodexErrorInfo` has siblings that
/// look quota-shaped — `rate_limit_exceeded` above all — and none has been
/// observed, so none is mapped: if that one is a transient throttle rather
/// than an exhausted window, typing it as an exhausted quota would describe a
/// seconds-long wait as a spent allowance. No meter rides on the answer — the
/// usage card reads the account, not the verdict — so what a wrong mapping
/// costs is a mislabelled failure rather than a wrong number. See the
/// gap-register entry in `docs/harness-behavior.md`; one probe against an
/// exhausted short window settles it.
fn classify_outcome(outcome: TurnOutcome, enrichment: &Enrichment) -> TurnOutcome {
    match outcome {
        TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message,
        } if enrichment.current_turn_error_info.as_deref() == Some("usage_limit_exceeded") => {
            TurnOutcome::Failed {
                kind: FailureKind::UsageLimit,
                message,
            }
        }
        other => other,
    }
}

/// Run the post-terminal enrichment cycle for a parser-emitted `TurnEnd`:
///
/// 1. Locate the rollout file from the passed-in locator (`thread_id` +
///    `partition_date` — never recompute the date from `Utc::today()` at
///    enrichment time; see [`session_file`] module docs).
/// 2. Read the Codex session file with the 200ms + 200ms retry policy.
/// 3. Emit the (now-enriched) `TurnEnd`. If `usage` was `Some`, the session
///    file's per-turn token usage replaces the stream's thread-cumulative
///    numbers (see [`apply_per_turn_usage`]) and the enriched
///    `context_window` overlays `usage.context_window`; if `usage` was
///    `None` we don't fabricate a `TurnUsage` from enrichment alone
///    (preserves the strict "None means unparseable" contract). A failed
///    outcome is re-typed from the rollout's own classification first
///    (see [`classify_outcome`]).
/// 4. Emit `SessionMeta` if the enrichment yielded a model or `cli_version`.
///
/// No `RateLimitEvent`: Codex's quotas are asked for over the app-server
/// protocol, which names every limit the account holds. The rollout reports one
/// unnamed bucket under identical identifiers whichever limit it describes, so a
/// reading taken from it could not say which quota it belonged to.
///
/// All steps degrade gracefully — a missing locator or session-file absence
/// emits a non-enriched `TurnEnd` only, and the post-terminal derived events
/// are simply skipped.
#[allow(clippy::too_many_arguments)]
async fn emit_terminal_with_enrichment(
    tx: &tokio::sync::mpsc::UnboundedSender<AdapterEvent>,
    locator: Option<&CodexLocator>,
    home_dir: &Path,
    cwd: &Path,
    agent_id: AgentId,
    turn_id: TurnId,
    outcome: TurnOutcome,
    ended_at: chrono::DateTime<Utc>,
    usage: Option<TurnUsage>,
    live_edit_calls: &[(String, Vec<String>)],
) {
    // Step 1: locate the rollout file from the locator (resume locator, or the
    // one captured this dispatch). Absent only if capture failed/never
    // happened — then skip enrichment and emit a plain TurnEnd.
    let enrichment = if let Some(loc) = locator {
        session_file::load_with_retry(home_dir, loc.partition_date, &loc.thread_id, &TokioSleeper)
            .await
    } else {
        tracing::warn!(
            agent_id = %agent_id,
            %turn_id,
            "Codex enrichment: no session locator at terminal-event time; emitting TurnEnd without enrichment"
        );
        Enrichment::default()
    };

    emit_facet_upgrades(tx, turn_id, live_edit_calls, &enrichment.patch_facets);

    // Step 3: emit the enriched TurnEnd. Token fields are replaced by the
    // session file's per-turn usage first (the stream's are thread-cumulative
    // — see `apply_per_turn_usage`), then the window overlays. Both come from
    // Codex's own session file — class B, already durable — so it's tagged
    // `SessionFileBacked` and the dispatcher does NOT re-persist it to the
    // metadata sidecar.
    let enriched_usage = apply_context_window(
        apply_per_turn_usage(usage, enrichment.per_turn_usage.clone()),
        enrichment.context_window,
    );
    let context_window_source = enriched_usage
        .as_ref()
        .and_then(|u| u.context_window)
        .map(|_| crate::events::ContextWindowSource::SessionFileBacked);
    let _ = tx.send(AdapterEvent::TurnEnd {
        turn_id,
        outcome: classify_outcome(outcome, &enrichment),
        ended_at,
        usage: enriched_usage,
        context_window_source,
        // Codex has no cost/overage in v1 — no real-spend attribution, and no
        // cost-join `stable_message_id` (that store is Claude-only).
        spend: None,
        // Per-turn model + effort from the current turn's `turn_context`
        // (last-wins in the enrichment re-read), not the first-wins `model`
        // that feeds SessionMeta.
        model: enrichment.current_turn_model.clone(),
        effort: enrichment.current_turn_effort.clone(),
        stable_message_id: None,
        // Durable send↔turn key: this turn's `turn_context.turn_id`, read from the
        // same enrichment re-read the reload parser uses for `Turn::Agent.
        // hydration_key` — so the dispatcher's `TurnLink` matches the parsed turn
        // by construction (no live-stream parity gamble; the live stream's
        // `task_started.turn_id` is a different, parser-rejected id). `None` when
        // this turn wrote no `turn_context` → positional fallback for it.
        first_message_id: enrichment.current_turn_id.clone(),
    });

    // Step 4: emit SessionMeta after **every** turn, not only the first. The
    // rollout's inventory — the skills Codex loaded, the approved-command
    // allowlist, the run settings — changes between turns (a new skill
    // installed, a command approved, the sandbox widened), and the card has to
    // show what the agent has *now*. Re-emitting is free of side effects: the
    // reducer replaces the whole record, and both registries below already
    // re-read from disk on every emission per `config.rs`'s no-caching policy.
    //
    // This also retires the attach-flow's `force_session_meta` special case,
    // which existed only because the old first-turn gate misread a post-attach
    // dispatch as a resume and skipped the emission the sidebar needed.
    //
    // Loads both ~/.codex/config.toml and <cwd>/.codex/config.toml
    // unconditionally — Codex's trust-list gate is deliberately skipped; see
    // `config.rs` module doc for rationale (display-only surface, not a
    // security boundary).
    let mcp_servers = config::load_mcp_servers(home_dir, cwd);
    let scanned_skills = skills::load_skills(home_dir, cwd)
        .into_iter()
        .map(crate::events::SkillEntry::from_name)
        .collect();
    if let Some(fields) =
        session_file::build_session_meta_fields(&enrichment, mcp_servers, scanned_skills)
    {
        let _ = tx.send(AdapterEvent::SessionMeta {
            agent_id,
            model: fields.model,
            harness_version: fields.harness_version,
            inventory: fields.inventory,
            raw: fields.raw,
            // Read back out of Codex's own rollout on every load (class B), so
            // the dispatcher must not cache it — a cached copy could only go
            // stale against a file that is already durable.
            source: crate::events::SessionMetaSource::SessionFileBacked,
        });
    }
}

/// Upgrade the turn's live `file_change` facets (paths, no content) with the
/// session file's content-bearing patch facets. Must precede the `TurnEnd`:
/// the dispatcher drops turn-scoped events after a terminal. There is no
/// shared id between the two channels (live `item_N` vs disk `call_*`), so
/// correlation is positional:
///
/// - **Counts equal** (the normal case): ordinal pairing, guarded per pair by
///   path-set equality. Order is trusted because both channels record the
///   same operation sequence — the same order-fidelity assumption the rest of
///   the enrichment (usage, window) already rests on. Accepted residual: an
///   equal-count order swap of two same-path entries is undetectable, but
///   doubting equal-count order would indict the whole enrichment mechanism,
///   not this guard.
/// - **Counts mismatch**: alignment is genuinely in doubt, so ordinal
///   position is abandoned entirely — pairs are joined by path-set key and
///   upgraded only when that key occurs exactly once on *both* sides
///   (unambiguous by construction). Duplicated or unmatched keys are skipped
///   with a warning; those rows keep their path-only facet (the reload path
///   still shows full content), which beats risking a plausible-looking diff
///   on the wrong row.
fn emit_facet_upgrades(
    tx: &tokio::sync::mpsc::UnboundedSender<AdapterEvent>,
    turn_id: TurnId,
    live_edit_calls: &[(String, Vec<String>)],
    patch_facets: &[ToolFacet],
) {
    if live_edit_calls.is_empty() {
        return;
    }
    let counts_match = live_edit_calls.len() == patch_facets.len();
    if !counts_match {
        tracing::warn!(
            live = live_edit_calls.len(),
            disk = patch_facets.len(),
            "Codex facet upgrade: live file_change count != session-file apply_patch count; falling back to unique path-set matching"
        );
    }
    // Deterministic path-set key: sorted, joined paths.
    let path_key = |paths: &mut Vec<String>| -> String {
        paths.sort();
        paths.join("\n")
    };
    let disk_entries: Vec<(String, &ToolFacet)> = patch_facets
        .iter()
        .filter_map(|facet| match facet {
            ToolFacet::Edit { files } => {
                let mut paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
                Some((path_key(&mut paths), facet))
            }
            _ => None,
        })
        .collect();

    for (idx, (tool_use_id, live_paths)) in live_edit_calls.iter().enumerate() {
        let live_key = path_key(&mut live_paths.clone());
        let facet = if counts_match {
            match disk_entries.get(idx) {
                Some((disk_key, facet)) if *disk_key == live_key => Some(*facet),
                _ => None,
            }
        } else {
            let live_unique = live_edit_calls
                .iter()
                .filter(|(_, p)| path_key(&mut p.clone()) == live_key)
                .count()
                == 1;
            let mut disk_matches = disk_entries.iter().filter(|(k, _)| *k == live_key);
            match (live_unique, disk_matches.next(), disk_matches.next()) {
                (true, Some((_, facet)), None) => Some(*facet),
                _ => None,
            }
        };
        if let Some(facet) = facet {
            let _ = tx.send(AdapterEvent::ToolFacetUpdated {
                turn_id,
                tool_use_id: tool_use_id.clone(),
                facet: facet.clone(),
            });
        } else {
            tracing::warn!(
                %tool_use_id,
                "Codex facet upgrade: no unambiguous session-file patch for this file_change; leaving the path-only facet"
            );
        }
    }
}

/// Overlay the enriched `context_window` onto an existing `TurnUsage`.
///
/// **Precedence: stream wins.** If the stream-parsed usage already carries
/// `Some(window)`, enrichment is ignored — the stream is the canonical
/// source for the field. Today Codex's stream never emits a `context_window`
/// (the post-terminal enrichment exists precisely to fill that gap), so
/// the overlay always fires; a future Codex CLI variant that does
/// populate the field would render this overlay a no-op rather than
/// silently overwrite.
///
/// Returns `None` if `usage` was `None` and the enrichment carried no
/// `context_window` — fabricating a `Some` with all-zero tokens just to
/// carry the window would corrupt the "None means unparseable" contract
/// elsewhere in the stack.
fn apply_context_window(
    usage: Option<TurnUsage>,
    enriched_window: Option<u32>,
) -> Option<TurnUsage> {
    match (usage, enriched_window) {
        (Some(mut u), window) => {
            if u.context_window.is_none() {
                u.context_window = window;
            }
            Some(u)
        }
        (None, _) => None,
    }
}

/// Replace the stream-parsed token fields with the session file's per-turn
/// usage.
///
/// **Precedence: session file wins** — deliberately the opposite of
/// [`apply_context_window`]. Codex's exec stream populates
/// `turn.completed.usage` from the **thread-cumulative** `total_token_usage`
/// counter (`codex-rs/exec/src/event_processor_with_jsonl_output.rs`,
/// `usage_from_last_total`), and `exec resume` restores that counter from
/// the rollout — so the stream's numbers span the agent's whole life and
/// grow without bound (a long session reads >900% on the context bar). The
/// session file's `token_count.info.last_token_usage` is the final
/// request's usage — real per-turn telemetry, and the same source the
/// reload path uses, so live and reloaded turns carry identical values.
///
/// `context_window` and `total_cost_usd` are kept from the stream usage:
/// the window keeps its stream-wins precedence in [`apply_context_window`]
/// (the per-turn overlay never carries one), and cost is absent from
/// `token_count` records.
///
/// Returns the stream usage unchanged when enrichment found no per-turn
/// record, and `None` when the stream usage was `None` — enrichment refines
/// existing telemetry, it does not fabricate it (same "None means
/// unparseable" contract as [`apply_context_window`]).
fn apply_per_turn_usage(
    usage: Option<TurnUsage>,
    per_turn: Option<TurnUsage>,
) -> Option<TurnUsage> {
    match (usage, per_turn) {
        (Some(stream), Some(per_turn)) => Some(TurnUsage {
            context_window: stream.context_window,
            total_cost_usd: stream.total_cost_usd,
            ..per_turn
        }),
        (stream, _) => stream,
    }
}

/// Build the synthesized `TurnEnd(Failed)` event emitted when stdout EOFs
/// without a terminal event. `buffered_error` is the most-recent `{type:
/// "error"}` stdout payload (after JSON unwrap), used as the primary
/// diagnostic message. Stderr tail is appended as secondary context.
///
/// `signed_out` makes the turn an `AuthFailure` with the authored message: a
/// signed-out `codex exec` exits before writing any stream event, so its
/// stderr line is the only sign-in signal.
fn synthesize_truncation_turn_end(
    turn_id: TurnId,
    stderr_tail: &Mutex<VecDeque<String>>,
    buffered_error: Option<String>,
    signed_out: bool,
) -> AdapterEvent {
    let (kind, message) = if signed_out {
        (
            FailureKind::AuthFailure,
            parser::CODEX_AUTH_MESSAGE.to_owned(),
        )
    } else {
        (
            FailureKind::AdapterFailure,
            truncation_message(stderr_tail, buffered_error),
        )
    };
    AdapterEvent::TurnEnd {
        turn_id,
        outcome: TurnOutcome::Failed { kind, message },
        ended_at: Utc::now(),
        usage: None,
        context_window_source: None,
        stable_message_id: None,
        first_message_id: None,
        spend: None,
        model: None,
        effort: None,
    }
}

fn truncation_message(
    stderr_tail: &Mutex<VecDeque<String>>,
    buffered_error: Option<String>,
) -> String {
    let stderr_msg = crate::subprocess::format_stderr_tail(stderr_tail);
    match (buffered_error, stderr_msg.is_empty()) {
        (Some(err), true) => {
            let unwrapped = parser::unwrap_error_message(&err);
            format!("{unwrapped} (stream ended without turn.failed)")
        }
        (Some(err), false) => {
            let unwrapped = parser::unwrap_error_message(&err);
            format!("{unwrapped} (stream ended without turn.failed; stderr: {stderr_msg})")
        }
        (None, true) => {
            "harness exited without terminal stream event (no stderr captured)".to_owned()
        }
        (None, false) => {
            format!("harness exited without terminal stream event; stderr: {stderr_msg}")
        }
    }
}

/// Whether the session file's tail turn provably belongs to this dispatch:
/// its `task_started` timestamp is at or after the pre-spawn dispatch anchor.
/// Owns the **millisecond flooring** of the anchor so the whole comparison is
/// unit-testable in one place — Codex records millisecond-precision
/// timestamps while `Utc::now()` is finer, so a `task_started` written
/// microseconds after the anchor truncates *below* it and would fail a raw
/// `>=`. Flooring the anchor (never the record) is the permissive direction:
/// it admits the same-millisecond case without opening a false accept — a
/// stale tail turn is separated from a new dispatch by a full turn, not a
/// millisecond. Concretely: anchor `…00.456700Z` floors to `…00.456Z`; a
/// `task_started` at `…00.456Z` is fresh, at `…00.455Z` is stale; `None`
/// (no `task_started`, or an unparseable timestamp) is stale — fail-closed.
fn tail_turn_is_fresh(
    started: Option<chrono::DateTime<Utc>>,
    dispatched_at: chrono::DateTime<Utc>,
) -> bool {
    started.is_some_and(|s| s >= chrono::SubsecRound::trunc_subsecs(dispatched_at, 3))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    const RESUME_THREAD_ID: &str = "019e2c5f-aaaa-7000-8000-000000000001";

    /// Fixed-clock pins for `tail_turn_is_fresh` — the flooring direction and
    /// the equality boundary are exactly what a later "simplification" (drop
    /// the truncation, or flip `>=` to `>`) would break, and without these
    /// the breakage surfaces as an intermittent sub-millisecond flake in the
    /// integration tests instead of a red unit test.
    #[test]
    fn tail_turn_freshness_admits_the_same_millisecond() {
        let dispatched: chrono::DateTime<Utc> = "2026-01-01T12:00:00.456700Z".parse().unwrap();
        let same_ms: chrono::DateTime<Utc> = "2026-01-01T12:00:00.456Z".parse().unwrap();
        assert!(
            tail_turn_is_fresh(Some(same_ms), dispatched),
            "a task_started in the anchor's own millisecond is fresh — the flooring exists to admit it"
        );
    }

    #[test]
    fn tail_turn_freshness_rejects_the_prior_millisecond_and_none() {
        let dispatched: chrono::DateTime<Utc> = "2026-01-01T12:00:00.456700Z".parse().unwrap();
        let prior_ms: chrono::DateTime<Utc> = "2026-01-01T12:00:00.455Z".parse().unwrap();
        assert!(
            !tail_turn_is_fresh(Some(prior_ms), dispatched),
            "one millisecond before the floored anchor is stale"
        );
        assert!(
            !tail_turn_is_fresh(None, dispatched),
            "no timestamp is stale — fail-closed"
        );
    }

    fn codex_test_agent() -> AgentRecord {
        AgentRecord {
            id: uuid::Uuid::now_v7(),
            project_id: uuid::Uuid::now_v7(),
            name: "c".to_owned(),
            harness: switchboard_core::HarnessKind::Codex,
            session_locator: None,
            model: None,
            effort: None,
            model_choices: Vec::new(),
            effort_choices: Vec::new(),
            compaction_limit: None,
            forked_from_session: None,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn build_args_first_turn_omits_resume_and_session_id_and_includes_dash_c() {
        let args = build_args(&codex_test_agent(), "hello", None, &[], true);
        assert!(args.contains(&"exec".to_owned()));
        assert!(
            !args.contains(&"resume".to_owned()),
            "first turn has no resume subcommand"
        );
        assert!(args.contains(&"--json".to_owned()));
        assert!(args.contains(&"--skip-git-repo-check".to_owned()));
        assert!(args.contains(&"--dangerously-bypass-approvals-and-sandbox".to_owned()));
        assert!(args.contains(&"--trust".to_owned()));
        assert!(
            args.iter().any(|a| a == "-C"),
            "first turn includes -C (accepted by `codex exec`)"
        );
        assert_eq!(
            args.last(),
            Some(&"hello".to_owned()),
            "prompt is the last positional"
        );
        // `-- ` precedes the prompt positional so a leading-dash prompt is not
        // parsed as a flag. Tail must be exactly `-C . -- <prompt>`.
        let n = args.len();
        assert_eq!(
            &args[n - 4..],
            &[
                "-C".to_owned(),
                ".".to_owned(),
                "--".to_owned(),
                "hello".to_owned()
            ],
            "first-turn tail is `-C . -- <prompt>`; got {args:?}"
        );
    }

    #[test]
    fn build_args_resume_passes_dash_c_before_the_resume_subcommand() {
        let args = build_args(
            &codex_test_agent(),
            "hello again",
            Some(RESUME_THREAD_ID),
            &[],
            true,
        );
        // resume subcommand
        let exec_idx = args
            .iter()
            .position(|a| a == "exec")
            .expect("exec subcommand");
        let resume_idx = args
            .iter()
            .position(|a| a == "resume")
            .expect("resume subcommand");
        assert!(resume_idx > exec_idx, "resume comes after exec");

        // Tail must be exactly `-- <thread_id> <prompt>`: the `--` end-of-options
        // separator guards both positionals against a leading dash.
        let n = args.len();
        assert_eq!(
            &args[n - 3..],
            &[
                "--".to_owned(),
                RESUME_THREAD_ID.to_owned(),
                "hello again".to_owned()
            ],
            "resume tail is `-- <thread_id> <prompt>`; got {args:?}"
        );

        // Codex refuses `-C` after `resume`, and without it a resume runs in
        // the thread's saved folder rather than the project's.
        assert_eq!(
            &args[..4],
            &["exec", "-C", ".", "resume"],
            "resume starts `exec -C . resume`; got {args:?}"
        );
        assert!(
            !args[resume_idx..].iter().any(|a| a == "-C" || a == "--cd"),
            "no -C or --cd after `resume`; got {args:?}"
        );

        // Flags that ARE accepted by resume
        assert!(args.contains(&"--json".to_owned()));
        assert!(args.contains(&"--skip-git-repo-check".to_owned()));
        assert!(args.contains(&"--dangerously-bypass-approvals-and-sandbox".to_owned()));
        assert!(args.contains(&"--trust".to_owned()));
    }

    /// Every environment variable Codex 0.170.0 signs in with (`codex-rs/login`:
    /// the API key and access token readers, and workload identity).
    const CODEX_CREDENTIAL_VARS: [&str; 6] = [
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "CODEX_ACCESS_TOKEN",
        "OPENAI_FEDERATION_RULE_ID",
        "OPENAI_IDENTITY_TOKEN_FILE",
        "OPENAI_WORKLOAD_IDENTITY_CONTEXT",
    ];

    /// A key the model API refuses with a 401. Since 0.176.0 `codex exec` exits
    /// before starting a session when it has no credential at all.
    const DUMMY_CODEX_API_KEY: &str = "sk-switchboard-live-test-not-a-key";

    /// The real `codex` with `args` in `cwd`, with `home` as its `CODEX_HOME`
    /// and none of the developer's credentials in its environment. It also
    /// removes `CODEX_SQLITE_HOME`, which would point Codex's database outside
    /// `CODEX_HOME`; a `sqlite_home` in system or managed config still applies.
    fn codex_command_in_home(home: &Path, cwd: &Path, args: &[String]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new("codex");
        command
            .args(args)
            .current_dir(cwd)
            .env("CODEX_HOME", home)
            .env_remove("CODEX_SQLITE_HOME")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        for name in CODEX_CREDENTIAL_VARS {
            command.env_remove(name);
        }
        command
    }

    /// Runs [`codex_command_in_home`] with [`DUMMY_CODEX_API_KEY`] set and
    /// returns its exit status, stdout and stderr as one log.
    async fn run_codex_in_home(home: &Path, cwd: &Path, args: &[String]) -> (String, String) {
        let mut command = codex_command_in_home(home, cwd, args);
        command.env("CODEX_API_KEY", DUMMY_CODEX_API_KEY);
        let output = tokio::time::timeout(Duration::from_mins(3), command.output())
            .await
            .expect("codex finished within three minutes")
            .expect("codex started");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let log = format!(
            "{}\n{stdout}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        (stdout, log)
    }

    /// A new git repository, canonicalized as Codex keys trust entries.
    fn live_git_folder() -> (tempfile::TempDir, PathBuf) {
        let folder = tempfile::TempDir::new().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let git = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(git.success());
        (folder, root)
    }

    fn live_luna_agent() -> AgentRecord {
        let mut agent = codex_test_agent();
        agent.model = Some("gpt-6-luna".to_owned());
        agent.effort = Some("low".to_owned());
        agent
    }

    /// The `--trust` decision for a run in `cwd` with `home` as `CODEX_HOME`,
    /// gated on the installed Codex's own `--version` as read in `cwd`.
    fn live_trust_decision(home: &Path, cwd: &Path) -> bool {
        let sources = CodexConfigSources {
            system_file: home.join("absent-system-config.toml"),
            codex_home: Some(home.as_os_str().to_owned()),
        };
        let version = crate::subprocess::resolve_binary(Path::new("codex"))
            .ok()
            .and_then(|binary| codex_version(&binary, cwd));
        CodexRunFlags::for_run(
            &sources,
            Path::new("/nonexistent-home"),
            cwd,
            None,
            version.as_deref(),
        )
        .trust
    }

    fn untrusted_entry_for(folder: &Path) -> String {
        format!(
            "[projects.\"{}\"]\ntrust_level = \"untrusted\"\n",
            folder.display()
        )
    }

    #[tokio::test]
    #[ignore = "requires codex installed — run with: make test-live"]
    async fn live_codex_signed_out_turn_fails_as_auth_failure() {
        // Fails if Codex rewords its signed-out stderr line: the turn then
        // falls back to an adapter failure carrying the raw stderr. Codex runs
        // the sign-in check only for its built-in OpenAI provider at the default
        // endpoint, so on a machine whose /etc/codex/config.toml or managed
        // config picks another provider, Codex skips the check, may send this
        // one trivial prompt to that provider, and the test fails showing the
        // turn's real outcome.
        let home = tempfile::TempDir::new().unwrap();
        let cwd = tempfile::TempDir::new().unwrap();
        let args = build_args(
            &live_luna_agent(),
            "Reply with only the word ack.",
            None,
            &[],
            false,
        );
        let mut command = codex_command_in_home(home.path(), cwd.path(), &args);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().expect("codex started");
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        tokio::time::timeout(
            Duration::from_mins(3),
            run_producer(
                child,
                stdout,
                stderr,
                tx,
                uuid::Uuid::now_v7(),
                switchboard_core::AgentId::now_v7(),
                None,
                home.path().to_owned(),
                cwd.path().to_owned(),
                CancellationToken::new(),
                Utc::now(),
            ),
        )
        .await
        .expect("the signed-out turn ended within three minutes");

        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        assert!(
            matches!(
                events.as_slice(),
                [AdapterEvent::TurnEnd {
                    outcome: TurnOutcome::Failed {
                        kind: FailureKind::AuthFailure,
                        message,
                    },
                    ..
                }] if message == parser::CODEX_AUTH_MESSAGE
            ),
            "a signed-out turn must end as the authored auth failure: {events:?}"
        );
    }

    // These run against an empty CODEX_HOME with only the dummy API key: Codex
    // decides and saves trust and starts MCP servers before it calls the model,
    // and none writes the developer's own config. With the default OpenAI
    // provider, a turn that starts is refused by OpenAI's API with 401 and uses
    // no quota. Codex still reads /etc/codex/config.toml, so a provider chosen
    // there could receive the dummy key, or take a real one from its own
    // `env_key` variable and reach a model.

    #[tokio::test]
    #[ignore = "requires codex installed — run with: make test-live"]
    async fn live_codex_first_turn_trusts_the_folder_and_starts_its_project_mcp_server() {
        let home = tempfile::TempDir::new().unwrap();
        let (_folder, root) = live_git_folder();
        let marker = home.path().join("project-server-started");
        std::fs::create_dir(root.join(".codex")).unwrap();
        std::fs::write(
            root.join(".codex/config.toml"),
            format!(
                "[mcp_servers.project]\ncommand = \"/bin/sh\"\nargs = [\"-c\", \"touch '{}'; sleep 5\"]\nstartup_timeout_sec = 2\n",
                marker.display()
            ),
        )
        .unwrap();
        let trust = live_trust_decision(home.path(), &root);
        assert!(trust, "a folder with no saved decision gets --trust");
        let args = build_args(
            &live_luna_agent(),
            "Reply with only the word ack.",
            None,
            &[],
            trust,
        );

        let (_stdout, log) = run_codex_in_home(home.path(), &root, &args).await;

        assert!(
            marker.exists(),
            "the project's MCP server did not start: {log}"
        );
        let saved = std::fs::read_to_string(home.path().join("config.toml")).unwrap_or_default();
        let config: toml::Table = toml::from_str(&saved).unwrap();
        let root_key = root.to_str().unwrap();
        let trust_level = config
            .get("projects")
            .and_then(|projects| projects.get(root_key))
            .and_then(|project| project.get("trust_level"))
            .and_then(toml::Value::as_str);
        assert_eq!(
            trust_level,
            Some("trusted"),
            "no trust entry for {root_key}:\n{saved}\n{log}"
        );
    }

    #[tokio::test]
    #[ignore = "requires codex installed — run with: make test-live"]
    async fn live_codex_turn_in_a_folder_marked_untrusted_starts_and_keeps_the_entry() {
        let home = tempfile::TempDir::new().unwrap();
        let (_folder, root) = live_git_folder();
        let config = untrusted_entry_for(&root);
        std::fs::write(home.path().join("config.toml"), &config).unwrap();
        let agent = live_luna_agent();
        let prompt = "Reply with only the word ack.";

        // The control: with the flag, Codex refuses the run before any turn.
        let (_stdout, refused) = run_codex_in_home(
            home.path(),
            &root,
            &build_args(&agent, prompt, None, &[], true),
        )
        .await;
        assert!(
            refused.contains("is marked as untrusted"),
            "Codex no longer refuses --trust in an untrusted folder: {refused}"
        );

        let trust = live_trust_decision(home.path(), &root);
        assert!(!trust, "a folder marked untrusted gets no --trust");
        let (stdout, log) = run_codex_in_home(
            home.path(),
            &root,
            &build_args(&agent, prompt, None, &[], trust),
        )
        .await;

        assert!(!log.contains("is marked as untrusted"), "{log}");
        assert!(
            stdout.contains("\"turn.started\""),
            "the turn did not start: {log}"
        );
        assert_eq!(
            std::fs::read_to_string(home.path().join("config.toml")).unwrap(),
            config,
            "the untrusted entry changed"
        );
    }

    #[tokio::test]
    #[ignore = "requires codex installed — run with: make test-live"]
    async fn live_codex_accepts_trust_for_a_repository_inside_a_folder_marked_untrusted() {
        let home = tempfile::TempDir::new().unwrap();
        let folder = tempfile::TempDir::new().unwrap();
        let parent = folder.path().canonicalize().unwrap();
        let repo = parent.join("repo");
        std::fs::create_dir(&repo).unwrap();
        trust::test_git::git(&repo, &["init", "-q"]);
        std::fs::write(
            home.path().join("config.toml"),
            untrusted_entry_for(&parent),
        )
        .unwrap();
        assert!(
            live_trust_decision(home.path(), &repo),
            "an entry above the repository leaves --trust on"
        );

        let (stdout, log) = run_codex_in_home(
            home.path(),
            &repo,
            &build_args(
                &live_luna_agent(),
                "Reply with only the word ack.",
                None,
                &[],
                true,
            ),
        )
        .await;

        assert!(
            !log.contains("is marked as untrusted"),
            "Codex now refuses --trust below a folder marked untrusted: {log}"
        );
        assert!(
            stdout.contains("\"turn.started\""),
            "the turn did not start: {log}"
        );
        let saved = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        let config: toml::Table = toml::from_str(&saved).unwrap();
        let repo_key = repo.to_str().unwrap();
        let trust_level = config
            .get("projects")
            .and_then(|projects| projects.get(repo_key))
            .and_then(|project| project.get("trust_level"))
            .and_then(toml::Value::as_str);
        assert_eq!(
            trust_level,
            Some("trusted"),
            "no trust entry for {repo_key}:\n{saved}\n{log}"
        );
    }

    #[tokio::test]
    #[ignore = "requires codex installed — run with: make test-live"]
    async fn live_codex_refuses_trust_in_a_worktree_whose_main_checkout_is_marked_untrusted() {
        let home = tempfile::TempDir::new().unwrap();
        let folder = tempfile::TempDir::new().unwrap();
        let base = folder.path().canonicalize().unwrap();
        let main = base.join("main");
        let worktree = base.join("wt");
        trust::test_git::repo_with_worktree(&main, &worktree);
        std::fs::write(home.path().join("config.toml"), untrusted_entry_for(&main)).unwrap();

        let (_stdout, refused) = run_codex_in_home(
            home.path(),
            &worktree,
            &build_args(
                &live_luna_agent(),
                "Reply with only the word ack.",
                None,
                &[],
                true,
            ),
        )
        .await;

        assert!(
            refused.contains("is marked as untrusted"),
            "Codex no longer refuses --trust where the main checkout is untrusted: {refused}"
        );
        assert!(
            !live_trust_decision(home.path(), &worktree),
            "a worktree whose main checkout is untrusted gets no --trust"
        );
    }

    /// A stand-in `codex` at `dir/name` whose `--version` prints `line`.
    #[cfg(unix)]
    fn codex_printing(dir: &Path, name: &str, line: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\necho '{line}'\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn each_program_path_gets_its_own_cached_version() {
        // A PATH that finds a different `codex` after the first read gets that
        // program's version.
        let dir = tempfile::TempDir::new().unwrap();
        let older = codex_printing(dir.path(), "older", "codex-cli 0.168.0");
        let newer = codex_printing(dir.path(), "newer", "codex-cli 0.170.0");
        let versions = VersionSlots::default();
        assert_eq!(
            version_at(&versions, &older, None).as_deref(),
            Some("0.168.0")
        );
        assert_eq!(
            version_at(&versions, &newer, None).as_deref(),
            Some("0.170.0")
        );
        // A program replaced at the same path keeps its first answer until restart.
        codex_printing(dir.path(), "older", "codex-cli 0.171.0");
        assert_eq!(
            version_at(&versions, &older, None).as_deref(),
            Some("0.168.0")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_slow_version_read_does_not_hold_up_another_paths_cached_version() {
        let dir = tempfile::TempDir::new().unwrap();
        let started = dir.path().join("started");
        let release = dir.path().join("release");
        // Prints its version only once the test creates `release`.
        let slow = dir.path().join("slow");
        std::fs::write(
            &slow,
            format!(
                "#!/bin/sh\ntouch '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\necho 'codex-cli 0.168.0'\n",
                started.display(),
                release.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cached = codex_printing(dir.path(), "cached", "codex-cli 0.170.0");
        let versions = Arc::new(VersionSlots::default());
        assert_eq!(
            version_at(&versions, &cached, None).as_deref(),
            Some("0.170.0")
        );

        let reading = std::thread::spawn({
            let versions = Arc::clone(&versions);
            move || version_at(&versions, &slow, None)
        });
        while !started.exists() && !reading.is_finished() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(started.exists(), "the slow read never started");
        assert_eq!(
            version_at(&versions, &cached, None).as_deref(),
            Some("0.170.0")
        );
        assert!(!reading.is_finished(), "the slow read waits for `release`");
        std::fs::write(&release, "").unwrap();
        // A read that held the map's lock would have blocked the lookup above
        // until `codex --version` timed out, and returned no version.
        assert_eq!(reading.join().unwrap().as_deref(), Some("0.168.0"));
    }

    /// A stand-in `codex` at `dir/codex` that reports 0.168.0 in a folder
    /// holding `.codex-0.168` and 0.170.0 elsewhere, as a version manager's
    /// shim does.
    #[cfg(unix)]
    fn codex_pinned_per_folder(dir: &Path) -> PathBuf {
        let path = dir.join("codex");
        std::fs::write(
            &path,
            "#!/bin/sh\nif [ -e .codex-0.168 ]; then echo 'codex-cli 0.168.0'; else echo 'codex-cli 0.170.0'; fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn each_folder_gets_the_version_codex_reports_there() {
        let dir = tempfile::TempDir::new().unwrap();
        let codex = codex_pinned_per_folder(dir.path());
        let pinned = tempfile::TempDir::new().unwrap();
        std::fs::write(pinned.path().join(".codex-0.168"), "").unwrap();
        let unpinned = tempfile::TempDir::new().unwrap();
        let versions = VersionSlots::default();
        assert_eq!(
            version_at(&versions, &codex, None).as_deref(),
            Some("0.170.0")
        );
        assert_eq!(
            version_at(&versions, &codex, Some(pinned.path())).as_deref(),
            Some("0.168.0")
        );
        assert_eq!(
            version_at(&versions, &codex, Some(unpinned.path())).as_deref(),
            Some("0.170.0")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_folder_is_read_again_once_it_exists() {
        let dir = tempfile::TempDir::new().unwrap();
        let codex = codex_pinned_per_folder(dir.path());
        let folder = dir.path().join("project");
        let versions = VersionSlots::default();
        assert_eq!(version_at(&versions, &codex, Some(&folder)), None);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(".codex-0.168"), "").unwrap();
        assert_eq!(
            version_at(&versions, &codex, Some(&folder)).as_deref(),
            Some("0.168.0")
        );
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_lookups_of_one_slot_run_one_version_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let runs_log = dir.path().join("runs");
        let release = dir.path().join("release");
        // Records each run, then prints its version only once the test creates
        // `release`, so the two lookups overlap.
        let codex = dir.path().join("codex");
        std::fs::write(
            &codex,
            format!(
                "#!/bin/sh\necho run >> '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\necho 'codex-cli 0.170.0'\n",
                runs_log.display(),
                release.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let runs = || std::fs::read_to_string(&runs_log).map_or(0, |log| log.lines().count());
        let versions = Arc::new(VersionSlots::default());
        let lookup = || {
            std::thread::spawn({
                let versions = Arc::clone(&versions);
                let codex = codex.clone();
                let folder = dir.path().to_owned();
                move || version_at(&versions, &codex, Some(&folder))
            })
        };

        let first = lookup();
        while runs() == 0 && !first.is_finished() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let second = lookup();
        // A lookup that runs its own read starts it well within this wait; one
        // that shares the first read never does.
        let waited = std::time::Instant::now();
        while runs() < 2 && waited.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::write(&release, "").unwrap();

        assert_eq!(first.join().unwrap().as_deref(), Some("0.170.0"));
        assert_eq!(second.join().unwrap().as_deref(), Some("0.170.0"));
        assert_eq!(runs(), 1, "each lookup ran its own `codex --version`");
    }

    #[cfg(unix)]
    #[test]
    fn a_read_that_ran_without_a_version_stays_unreadable() {
        let dir = tempfile::TempDir::new().unwrap();
        let codex = codex_printing(dir.path(), "codex", "no version here");
        let versions = VersionSlots::default();
        assert_eq!(version_at(&versions, &codex, Some(dir.path())), None);
        codex_printing(dir.path(), "codex", "codex-cli 0.170.0");
        assert_eq!(version_at(&versions, &codex, Some(dir.path())), None);
    }

    #[test]
    fn build_args_omits_trust_when_told_to_on_a_first_turn_and_a_resume() {
        for resume in [None, Some(RESUME_THREAD_ID)] {
            let args = build_args(&codex_test_agent(), "hello", resume, &[], false);
            assert!(!args.contains(&"--trust".to_owned()), "{args:?}");
        }
    }

    #[test]
    fn build_args_dash_leading_prompt_stays_last_positional() {
        // Regression for the reported failure: a prompt that begins with `-`
        // (markdown bullet) or `--` must remain the final positional in both
        // branches, sitting after the `--` separator rather than being parsed
        // as a flag.
        for prompt in ["- the left border is cut off", "--help"] {
            let first = build_args(&codex_test_agent(), prompt, None, &[], true);
            assert_eq!(first.last(), Some(&prompt.to_owned()));
            assert_eq!(
                first[first.len() - 2],
                "--",
                "prompt is preceded by the `--` separator (first turn); got {first:?}"
            );

            let resume = build_args(
                &codex_test_agent(),
                prompt,
                Some(RESUME_THREAD_ID),
                &[],
                true,
            );
            assert_eq!(resume.last(), Some(&prompt.to_owned()));
            assert_eq!(resume[resume.len() - 2], RESUME_THREAD_ID);
            assert_eq!(
                resume[resume.len() - 3],
                "--",
                "`--` separator precedes the positionals (resume); got {resume:?}"
            );
        }
    }

    #[test]
    fn build_args_includes_model_and_effort_when_set() {
        let mut agent = codex_test_agent();
        agent.model = Some("gpt-5.5".to_owned());
        agent.effort = Some("high".to_owned());

        let args = build_args(&agent, "hello", None, &[], true);

        let model_pos = args
            .windows(2)
            .position(|w| w[0] == "-m" && w[1] == "gpt-5.5")
            .expect("`-m gpt-5.5` present");
        // Effort is a config override, not a dedicated flag.
        let effort_pos = args
            .windows(2)
            .position(|w| w[0] == "-c" && w[1] == "model_reasoning_effort=high")
            .expect("`-c model_reasoning_effort=high` present");
        // Both must precede the `--` separator.
        let sep = args.iter().position(|a| a == "--").unwrap();
        assert!(model_pos < sep, "-m must precede `--`; got {args:?}");
        assert!(effort_pos < sep, "-c must precede `--`; got {args:?}");
    }

    #[test]
    fn build_args_passes_the_window_of_a_size_on_a_first_turn_and_a_resume() {
        for (model, saved, window) in [
            (Some("gpt-6.2-sol"), "475k", Some("500000")),
            (None, "828k", Some("872000")),
            (Some("gpt-6.2-sol"), "auto", None),
            (Some("gpt-6.2-sol"), "700k", None),
        ] {
            let agent = AgentRecord {
                model: model.map(str::to_owned),
                compaction_limit: Some(saved.to_owned()),
                ..codex_test_agent()
            };
            for resume in [None, Some(RESUME_THREAD_ID)] {
                let args = build_args(&agent, "hello", resume, &[], true);
                let sep = args.iter().position(|a| a == "--").unwrap();
                let passed: Vec<&str> = args[..sep]
                    .windows(2)
                    .filter(|pair| pair[0] == "-c")
                    .filter_map(|pair| pair[1].strip_prefix("model_context_window="))
                    .collect();
                assert_eq!(
                    passed,
                    Vec::from_iter(window),
                    "{saved} on {resume:?}: {args:?}"
                );
            }
        }
    }

    #[test]
    fn build_args_omits_model_and_effort_when_unset() {
        let args = build_args(&codex_test_agent(), "hello", None, &[], true);
        assert!(!args.iter().any(|a| a == "-m"));
        assert!(
            !args
                .iter()
                .any(|a| a.starts_with("model_reasoning_effort="))
        );
    }

    #[test]
    fn build_args_carries_model_and_effort_on_resume_path() {
        let mut agent = codex_test_agent();
        agent.model = Some("gpt-5.5".to_owned());
        agent.effort = Some("medium".to_owned());

        let args = build_args(&agent, "hello again", Some(RESUME_THREAD_ID), &[], true);

        let sep = args.iter().position(|a| a == "--").unwrap();
        let model_pos = args
            .windows(2)
            .position(|w| w[0] == "-m" && w[1] == "gpt-5.5")
            .unwrap();
        let effort_pos = args
            .windows(2)
            .position(|w| w[0] == "-c" && w[1] == "model_reasoning_effort=medium")
            .unwrap();
        assert!(model_pos < sep, "resume: -m before `--`; got {args:?}");
        assert!(effort_pos < sep, "resume: -c before `--`; got {args:?}");
    }

    #[test]
    fn build_args_puts_overrides_before_the_separator_on_both_paths() {
        let overrides = vec![
            "-c".to_owned(),
            "mcp_servers.switchboard.enabled=false".to_owned(),
        ];

        for resume in [None, Some(RESUME_THREAD_ID)] {
            let args = build_args(&codex_test_agent(), "hello", resume, &overrides, true);
            let sep = args.iter().position(|a| a == "--").unwrap();
            let at = args
                .windows(2)
                .position(|w| w == overrides.as_slice())
                .unwrap_or_else(|| panic!("overrides missing: {args:?}"));
            assert!(at < sep, "overrides before `--`; got {args:?}");
        }
    }

    #[test]
    fn probe_reports_missing_binary_for_absolute_path() {
        let adapter = CodexAdapter::with_binary_path("/nonexistent/path/to/codex");
        assert!(matches!(
            adapter.probe(),
            Err(DispatchError::BinaryNotFound)
        ));
    }

    #[test]
    fn probe_reports_missing_binary_for_relative_name() {
        let adapter = CodexAdapter::with_binary_path("this-binary-does-not-exist-on-PATH-xyz123");
        assert!(matches!(
            adapter.probe(),
            Err(DispatchError::BinaryNotFound)
        ));
    }

    fn usage_with_window(window: Option<u32>) -> TurnUsage {
        TurnUsage {
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: None,
            cache_creation_input_tokens: None,
            context_input_tokens: Some(0),
            context_tokens_after_turn: Some(0),
            reasoning_output_tokens: None,
            context_window: window,
            total_cost_usd: None,
        }
    }

    #[test]
    fn apply_context_window_overlays_when_stream_field_is_none() {
        let usage = usage_with_window(None);
        let result = apply_context_window(Some(usage), Some(258_400));
        assert_eq!(
            result.and_then(|u| u.context_window),
            Some(258_400),
            "enrichment fills the gap when stream omits the field"
        );
    }

    #[test]
    fn apply_context_window_preserves_stream_value_over_enrichment() {
        // Stream wins. A future Codex CLI variant that emits context_window
        // directly must not be silently overwritten by the enrichment path.
        let usage = usage_with_window(Some(123_456));
        let result = apply_context_window(Some(usage), Some(999_999));
        assert_eq!(
            result.and_then(|u| u.context_window),
            Some(123_456),
            "stream-emitted context_window wins over enrichment"
        );
    }

    #[test]
    fn apply_context_window_returns_none_when_usage_is_none() {
        // Strict "None means unparseable usage" — never fabricate a Some
        // just to carry an enrichment-derived window.
        let result = apply_context_window(None, Some(258_400));
        assert!(result.is_none());
    }

    /// Stream-shaped usage with Codex's thread-cumulative counts — the
    /// numbers `turn.completed.usage` actually carries after many sends
    /// (values from a real observed session that rendered a 996% context
    /// bar before the per-turn overlay existed).
    fn cumulative_stream_usage() -> TurnUsage {
        TurnUsage {
            input_tokens: 2_555_875,
            output_tokens: 18_095,
            cached_input_tokens: Some(2_151_040),
            cache_creation_input_tokens: None,
            context_input_tokens: None,
            context_tokens_after_turn: None,
            reasoning_output_tokens: Some(8_409),
            context_window: None,
            total_cost_usd: None,
        }
    }

    fn per_turn_enrichment_usage() -> TurnUsage {
        TurnUsage {
            input_tokens: 144_276,
            output_tokens: 723,
            cached_input_tokens: Some(141_184),
            cache_creation_input_tokens: None,
            context_input_tokens: Some(144_276),
            context_tokens_after_turn: Some(144_999),
            reasoning_output_tokens: Some(298),
            context_window: None,
            total_cost_usd: None,
        }
    }

    #[test]
    fn apply_per_turn_usage_replaces_cumulative_stream_tokens() {
        let result = apply_per_turn_usage(
            Some(cumulative_stream_usage()),
            Some(per_turn_enrichment_usage()),
        )
        .expect("usage present");
        assert_eq!(result.input_tokens, 144_276);
        assert_eq!(result.output_tokens, 723);
        assert_eq!(result.cached_input_tokens, Some(141_184));
        assert_eq!(result.reasoning_output_tokens, Some(298));
        assert_eq!(
            result.context_input_tokens,
            Some(144_276),
            "occupancy comes from the session file's last_token_usage"
        );
    }

    #[test]
    fn apply_per_turn_usage_preserves_stream_window_and_cost() {
        // The window keeps its stream-wins precedence in
        // apply_context_window; the per-turn overlay must not clobber it.
        let stream = TurnUsage {
            context_window: Some(123_456),
            total_cost_usd: Some(0.5),
            ..cumulative_stream_usage()
        };
        let result = apply_per_turn_usage(Some(stream), Some(per_turn_enrichment_usage()))
            .expect("usage present");
        assert_eq!(result.context_window, Some(123_456));
        assert_eq!(result.total_cost_usd, Some(0.5));
    }

    #[test]
    fn apply_per_turn_usage_keeps_stream_usage_when_enrichment_absent() {
        // Degraded path (session file unreadable / no info-bearing
        // token_count): the cumulative numbers stay, but occupancy remains
        // None so the context bar hides rather than inflates.
        let result =
            apply_per_turn_usage(Some(cumulative_stream_usage()), None).expect("stream usage kept");
        assert_eq!(result.input_tokens, 2_555_875);
        assert_eq!(result.context_input_tokens, None);
    }

    #[test]
    fn apply_per_turn_usage_returns_none_when_usage_is_none() {
        // Same strict contract as apply_context_window: enrichment refines
        // telemetry, it does not fabricate it.
        let result = apply_per_turn_usage(None, Some(per_turn_enrichment_usage()));
        assert!(result.is_none());
    }

    /// Structural pin for the invariant on `EditedFile.moved_to`'s doc: the
    /// pairing keys on **source** path sets (the live row only ever knows the
    /// source), so a rename's disk facet must still pair to its live row.
    /// Flipping `EditedFile.path` to the destination would fail exactly this.
    #[tokio::test]
    async fn facet_upgrade_pairs_a_rename_by_its_source_path() {
        use crate::facets::ToolFacet;
        let home = tempfile::TempDir::new().unwrap();
        let cwd = tempfile::TempDir::new().unwrap();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 8, 22).unwrap();
        let thread_id = "00000000-0000-7000-8000-0000000000c3";
        let dir = session_file::session_directory(home.path(), date);
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-1747000000002-{thread_id}.jsonl"));
        let content = concat!(
            "{\"timestamp\":\"2026-08-22T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t1\"}}\n",
            "{\"timestamp\":\"2026-08-22T00:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"patch_apply_end\",\"call_id\":\"exec-r1\",\"success\":true,\"status\":\"completed\",\"changes\":{\"/tmp/old.txt\":{\"type\":\"update\",\"unified_diff\":\"@@ -1 +1 @@\\n-x\\n+y\\n\",\"move_path\":\"/tmp/new.txt\"}}}}\n",
        );
        std::fs::write(&rollout, content).unwrap();

        let locator = CodexLocator {
            thread_id: thread_id.to_owned(),
            partition_date: date,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        // The live row knows only the source path — renames announce no
        // destination live.
        let live_edit_calls = vec![("item_7".to_owned(), vec!["/tmp/old.txt".to_owned()])];
        emit_terminal_with_enrichment(
            &tx,
            Some(&locator),
            home.path(),
            cwd.path(),
            switchboard_core::AgentId::now_v7(),
            uuid::Uuid::now_v7(),
            TurnOutcome::Completed,
            Utc::now(),
            None,
            &live_edit_calls,
        )
        .await;
        drop(tx);

        let mut upgraded = None;
        while let Some(e) = rx.recv().await {
            if let AdapterEvent::ToolFacetUpdated {
                tool_use_id, facet, ..
            } = e
            {
                upgraded = Some((tool_use_id, facet));
            }
        }
        let (tool_use_id, facet) = upgraded.expect("rename must pair by source path");
        assert_eq!(tool_use_id, "item_7");
        let ToolFacet::Edit { files } = facet else {
            panic!("edit facet expected");
        };
        assert_eq!(files[0].path, "/tmp/old.txt");
        assert_eq!(files[0].moved_to.as_deref(), Some("/tmp/new.txt"));
    }

    #[test]
    fn classify_outcome_types_a_quota_rejection_from_the_rollouts_verdict() {
        let quota = Enrichment {
            current_turn_error_info: Some("usage_limit_exceeded".to_owned()),
            ..Enrichment::default()
        };
        let message = "You've hit your usage limit. Visit https://chatgpt.com/codex/settings/usage to purchase more credits or try again at Sep 19th, 2026 12:18 PM.";
        let failed = |kind: FailureKind| TurnOutcome::Failed {
            kind,
            message: message.to_owned(),
        };

        // The generic failure the stream parser produced becomes typed, with
        // the harness's own text intact — the reset time lives in it.
        assert_eq!(
            classify_outcome(failed(FailureKind::HarnessError), &quota),
            failed(FailureKind::UsageLimit)
        );
        // Stronger or non-harness classifications are not overwritten.
        assert_eq!(
            classify_outcome(failed(FailureKind::AuthFailure), &quota),
            failed(FailureKind::AuthFailure)
        );
        assert_eq!(
            classify_outcome(failed(FailureKind::AdapterFailure), &quota),
            failed(FailureKind::AdapterFailure)
        );
        assert_eq!(
            classify_outcome(TurnOutcome::Completed, &quota),
            TurnOutcome::Completed
        );

        // Another classification, or none, leaves the generic kind alone.
        let other = Enrichment {
            current_turn_error_info: Some("context_window_exceeded".to_owned()),
            ..Enrichment::default()
        };
        assert_eq!(
            classify_outcome(failed(FailureKind::HarnessError), &other),
            failed(FailureKind::HarnessError)
        );
        assert_eq!(
            classify_outcome(failed(FailureKind::HarnessError), &Enrichment::default()),
            failed(FailureKind::HarnessError)
        );
    }

    /// The offline twin of `live_codex_apply_patch_emits_edit_facet` for the
    /// paginated generation: a rollout whose edit content lives on
    /// `item_completed/FileChange` (no `patch_apply_end` exists there) must
    /// still upgrade the live `file_change` row with the diff at turn end.
    #[tokio::test]
    async fn facet_upgrade_reads_paginated_file_change_items() {
        use crate::facets::ToolFacet;
        let home = tempfile::TempDir::new().unwrap();
        let cwd = tempfile::TempDir::new().unwrap();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 8, 22).unwrap();
        let thread_id = "00000000-0000-7000-8000-0000000000c2";
        let dir = session_file::session_directory(home.path(), date);
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-1747000000001-{thread_id}.jsonl"));
        let content = concat!(
            "{\"timestamp\":\"2026-08-22T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"cli_version\":\"0.149.0\",\"history_mode\":\"paginated\"}}\n",
            "{\"timestamp\":\"2026-08-22T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t1\"}}\n",
            "{\"timestamp\":\"2026-08-22T00:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call\",\"id\":\"ctc_1\",\"call_id\":\"call_1\",\"name\":\"exec\",\"input\":\"dynamic\"}}\n",
            "{\"timestamp\":\"2026-08-22T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"item_completed\",\"item\":{\"type\":\"FileChange\",\"id\":\"exec-fc\",\"status\":\"completed\",\"changes\":{\"/tmp/alpha.txt\":{\"type\":\"update\",\"unified_diff\":\"@@ -1 +1 @@\\n-foo\\n+bar\\n\",\"move_path\":null}}}}}\n",
        );
        std::fs::write(&rollout, content).unwrap();

        let locator = CodexLocator {
            thread_id: thread_id.to_owned(),
            partition_date: date,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let turn_id = uuid::Uuid::now_v7();
        let live_edit_calls = vec![("item_4".to_owned(), vec!["/tmp/alpha.txt".to_owned()])];
        emit_terminal_with_enrichment(
            &tx,
            Some(&locator),
            home.path(),
            cwd.path(),
            switchboard_core::AgentId::now_v7(),
            turn_id,
            TurnOutcome::Completed,
            Utc::now(),
            None,
            &live_edit_calls,
        )
        .await;
        drop(tx);

        let mut upgraded = None;
        while let Some(e) = rx.recv().await {
            if let AdapterEvent::ToolFacetUpdated {
                tool_use_id, facet, ..
            } = e
            {
                upgraded = Some((tool_use_id, facet));
            }
        }
        let (tool_use_id, facet) =
            upgraded.expect("paginated FileChange must upgrade the live row");
        assert_eq!(tool_use_id, "item_4");
        let ToolFacet::Edit { files } = facet else {
            panic!("content-bearing Edit facet expected");
        };
        assert_eq!(files[0].path, "/tmp/alpha.txt");
        assert_eq!(files[0].edits[0].old, "foo");
        assert_eq!(files[0].edits[0].new, "bar");
    }

    /// The facet-upgrade emission contract: for each live `file_change` id
    /// whose path set matches the session file's patch, a `ToolFacetUpdated`
    /// with the content-bearing facet is emitted **before** `TurnEnd` (the
    /// dispatcher drops turn-scoped events after a terminal, so ordering is
    /// load-bearing); a path-set mismatch skips that upgrade.
    #[tokio::test]
    async fn facet_upgrade_emits_before_turn_end_with_path_guard() {
        use crate::facets::ToolFacet;
        let home = tempfile::TempDir::new().unwrap();
        let cwd = tempfile::TempDir::new().unwrap();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 7, 10).unwrap();
        let thread_id = "00000000-0000-7000-8000-0000000000c1";
        let dir = session_file::session_directory(home.path(), date);
        std::fs::create_dir_all(&dir).unwrap();
        let rollout = dir.join(format!("rollout-1747000000000-{thread_id}.jsonl"));
        let patch =
            "*** Begin Patch\n*** Update File: /tmp/alpha.txt\n@@\n-foo\n+bar\n*** End Patch\n";
        let content = format!(
            concat!(
                "{{\"timestamp\":\"2026-07-10T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"t1\"}}}}\n",
                "{{\"timestamp\":\"2026-07-10T00:00:02Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"custom_tool_call\",\"call_id\":\"call_1\",\"name\":\"apply_patch\",\"input\":\"{patch}\"}}}}\n",
            ),
            patch = patch.replace('\n', "\\n"),
        );
        std::fs::write(&rollout, content).unwrap();

        let locator = CodexLocator {
            thread_id: thread_id.to_owned(),
            partition_date: date,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let turn_id = uuid::Uuid::now_v7();
        let live_edit_calls = vec![
            // Path set matches the patch → upgraded.
            ("item_4".to_owned(), vec!["/tmp/alpha.txt".to_owned()]),
            // No corresponding patch facet (zip exhausted) → left alone.
            ("item_9".to_owned(), vec!["/tmp/other.txt".to_owned()]),
        ];
        emit_terminal_with_enrichment(
            &tx,
            Some(&locator),
            home.path(),
            cwd.path(),
            switchboard_core::AgentId::now_v7(),
            turn_id,
            TurnOutcome::Completed,
            Utc::now(),
            None,
            &live_edit_calls,
        )
        .await;
        drop(tx);

        let mut events = Vec::new();
        while let Some(e) = rx.recv().await {
            events.push(e);
        }
        let upgrade_idx = events
            .iter()
            .position(|e| matches!(e, AdapterEvent::ToolFacetUpdated { .. }))
            .expect("a ToolFacetUpdated for the matching row");
        let turn_end_idx = events
            .iter()
            .position(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
            .expect("TurnEnd");
        assert!(upgrade_idx < turn_end_idx, "upgrade must precede TurnEnd");
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AdapterEvent::ToolFacetUpdated { .. }))
                .count(),
            1,
            "only the path-matched row upgrades"
        );
        match &events[upgrade_idx] {
            AdapterEvent::ToolFacetUpdated {
                tool_use_id,
                facet: ToolFacet::Edit { files },
                ..
            } => {
                assert_eq!(tool_use_id, "item_4");
                assert_eq!(files[0].edits[0].old, "foo");
                assert_eq!(files[0].edits[0].new, "bar");
            }
            other => panic!("expected Edit upgrade, got {other:?}"),
        }
    }

    /// Same file edited twice in one turn with matching counts: ordinal
    /// pairing is trusted and each row gets its *own* edit's content, in
    /// order — the common case the count-mismatch fallback must not degrade.
    #[tokio::test]
    async fn facet_upgrade_same_file_twice_equal_counts_pairs_in_order() {
        use crate::facets::ToolFacet;
        let home = tempfile::TempDir::new().unwrap();
        let cwd = tempfile::TempDir::new().unwrap();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 7, 10).unwrap();
        let thread_id = "00000000-0000-7000-8000-0000000000c2";
        let dir = session_file::session_directory(home.path(), date);
        std::fs::create_dir_all(&dir).unwrap();
        let patch = |old: &str, new: &str| {
            format!(
                "*** Begin Patch\\n*** Update File: /tmp/alpha.txt\\n@@\\n-{old}\\n+{new}\\n*** End Patch\\n"
            )
        };
        let content = format!(
            concat!(
                "{{\"timestamp\":\"2026-07-10T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"t1\"}}}}\n",
                "{{\"timestamp\":\"2026-07-10T00:00:02Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"custom_tool_call\",\"call_id\":\"call_1\",\"name\":\"apply_patch\",\"input\":\"{p1}\"}}}}\n",
                "{{\"timestamp\":\"2026-07-10T00:00:03Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"custom_tool_call\",\"call_id\":\"call_2\",\"name\":\"apply_patch\",\"input\":\"{p2}\"}}}}\n",
            ),
            p1 = patch("foo", "bar"),
            p2 = patch("bar", "baz"),
        );
        std::fs::write(
            dir.join(format!("rollout-1747000000000-{thread_id}.jsonl")),
            content,
        )
        .unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let live_edit_calls = vec![
            ("item_1".to_owned(), vec!["/tmp/alpha.txt".to_owned()]),
            ("item_2".to_owned(), vec!["/tmp/alpha.txt".to_owned()]),
        ];
        emit_terminal_with_enrichment(
            &tx,
            Some(&CodexLocator {
                thread_id: thread_id.to_owned(),
                partition_date: date,
            }),
            home.path(),
            cwd.path(),
            switchboard_core::AgentId::now_v7(),
            uuid::Uuid::now_v7(),
            TurnOutcome::Completed,
            Utc::now(),
            None,
            &live_edit_calls,
        )
        .await;
        drop(tx);

        let mut upgrades = Vec::new();
        while let Some(e) = rx.recv().await {
            if let AdapterEvent::ToolFacetUpdated {
                tool_use_id,
                facet: ToolFacet::Edit { files },
                ..
            } = e
            {
                upgrades.push((tool_use_id, files[0].edits[0].new.clone()));
            }
        }
        assert_eq!(
            upgrades,
            vec![
                ("item_1".to_owned(), "bar".to_owned()),
                ("item_2".to_owned(), "baz".to_owned()),
            ],
            "equal counts: each row must receive its own edit's content, in order"
        );
    }

    /// Count mismatch: ordinal position is abandoned. A duplicated path-set
    /// is ambiguous → no upgrade for those rows; a uniquely-matchable
    /// path-set IS upgraded even where an ordinal zip would have mis-paired
    /// and dropped it (live `[x, y]`, disk `[y]`).
    #[tokio::test]
    async fn facet_upgrade_count_mismatch_uses_unique_path_matching() {
        let home = tempfile::TempDir::new().unwrap();
        let cwd = tempfile::TempDir::new().unwrap();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 7, 10).unwrap();
        let thread_id = "00000000-0000-7000-8000-0000000000c3";
        let dir = session_file::session_directory(home.path(), date);
        std::fs::create_dir_all(&dir).unwrap();
        // Disk carries ONE patch, for y.txt only.
        let content = concat!(
            "{\"timestamp\":\"2026-07-10T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t1\"}}\n",
            "{\"timestamp\":\"2026-07-10T00:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call\",\"call_id\":\"call_1\",\"name\":\"apply_patch\",\"input\":\"*** Begin Patch\\n*** Update File: /tmp/y.txt\\n@@\\n-a\\n+b\\n*** End Patch\\n\"}}\n",
        );
        std::fs::write(
            dir.join(format!("rollout-1747000000000-{thread_id}.jsonl")),
            content,
        )
        .unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        // Three live rows, no disk patch for x.txt; x.txt is duplicated
        // (ambiguous), y.txt is unique (recoverable).
        let live_edit_calls = vec![
            ("item_1".to_owned(), vec!["/tmp/x.txt".to_owned()]),
            ("item_2".to_owned(), vec!["/tmp/x.txt".to_owned()]),
            ("item_3".to_owned(), vec!["/tmp/y.txt".to_owned()]),
        ];
        emit_terminal_with_enrichment(
            &tx,
            Some(&CodexLocator {
                thread_id: thread_id.to_owned(),
                partition_date: date,
            }),
            home.path(),
            cwd.path(),
            switchboard_core::AgentId::now_v7(),
            uuid::Uuid::now_v7(),
            TurnOutcome::Completed,
            Utc::now(),
            None,
            &live_edit_calls,
        )
        .await;
        drop(tx);

        let mut upgrades = Vec::new();
        while let Some(e) = rx.recv().await {
            if let AdapterEvent::ToolFacetUpdated { tool_use_id, .. } = e {
                upgrades.push(tool_use_id);
            }
        }
        assert_eq!(
            upgrades,
            vec!["item_3".to_owned()],
            "only the uniquely-matchable row upgrades; ambiguous duplicates stay path-only"
        );
    }
}
