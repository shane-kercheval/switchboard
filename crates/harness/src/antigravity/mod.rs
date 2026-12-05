//! Antigravity CLI harness module.
//!
//! Antigravity (binary `agy`) is Google's replacement for the Gemini CLI on
//! free / Google AI Pro / Ultra tiers. It is a Go-based client for a
//! server-side agent, with a contract distinct from every other harness:
//!
//! - **Two channels, deliberately.** Since agy 1.1.8 `-p` accepts
//!   `--output-format stream-json`, an NDJSON stream the adapter passes on
//!   every dispatch. It is adopted as the **control** channel only — the
//!   conversation id (`init`), tool failures (`step_update` `state:"ERROR"`),
//!   and the terminal verdict (`result`). **Displayed content still comes from
//!   the conversation transcript**, because the stream carries no reasoning
//!   text (probed: `agent_response` events have `text_delta` and `usage`, no
//!   `thinking`), and because live and hydrated views must reconstruct the same
//!   text from the same source or they diverge on reopen. The pre-stream
//!   detectors below remain beneath it as fallbacks: the two failure shapes
//!   that cannot be probed without destroying developer state (auth, quota) are
//!   exactly the ones not to cut over blind on, and `stream-json` is young —
//!   1.1.18 was still fixing a dropped stream that reported a failed turn as a
//!   clean success. Hence, for the turn's verdict: a stream *failure* is
//!   authoritative, a stream *success* only corroborates. A single tool step
//!   is the other way round: the transcript's result settles it, and the
//!   stream's report is used only when the transcript has none (see
//!   `AntigravityParserState::close_pending_tools`).
//! - **The stream is the fallback witness to a failed tool call.** agy 1.1.19
//!   wrote **no transcript record at all** for a tool call rejected during
//!   argument validation — the `step_index` sequence simply skipped it — so
//!   only the stream's `state:"ERROR"` step reported it, and reopened history
//!   cannot recover those (see the dangling-tool backstop in
//!   [`session_file`]). agy 1.4.2 writes the failure to the transcript as a
//!   `status:"ERROR"` result (1.4.9: `"INVALID"` for a call rejected before
//!   running), which then settles the step; the stream's report is used only
//!   for a call that still leaves no record.
//! - **One-shot process = one turn.** `agy -p` runs exactly one turn and
//!   exits. Process exit — not a stream/transcript record — remains the
//!   authoritative turn terminator; the pipes are then read to their end, or
//!   for at most `POST_EXIT_LIMIT` when a process `agy` left behind keeps one
//!   open. Exit codes became meaningful in the 1.1.x
//!   line (timeout and empty prompt exit 1; a prompt that is exactly a flag
//!   token exits 2), but outcome classification stays **signal-based** rather
//!   than gating on them: the full exit-code map is unprobed, and the stream
//!   plus stderr signals are sufficient.
//! - **Server-assigned conversation UUID.** The UUID is minted server-side and
//!   read from the stream's `init` event, which carries it on every turn
//!   including resumes. Two fallbacks survive beneath that, in order: this
//!   dispatch's private `--log-file` (a `… Created conversation <uuid>` line —
//!   a Google-internal debug string, so it is no longer trusted as primary),
//!   then a filesystem watch correlating `brain/<uuid>/` by prompt. Whichever
//!   binds is emitted as `SessionLocatorCaptured` and persisted by the
//!   dispatcher onto the agent's registry record.
//! - **Transcript-sourced content; stdout carries both channels.** Assistant
//!   text, `thinking`, and tool lifecycle come from tailing the conversation's
//!   preferred full transcript (or compact fallback; see [`paths`]). Raw stdout
//!   text is **not** displayed: on a resume `agy` replays the whole
//!   conversation's prior answers there, which would make each turn accumulate
//!   every earlier one. (The *stream* has no such problem — probed: a resume
//!   emits only the new turn's steps.) Non-stream stdout lines still feed the
//!   pre-stream control signals: the auth fast-fail below, `Error:` lines, and
//!   a "produced output" liveness signal — *not* a success signal, since a turn
//!   is `Completed` only on a transcript terminal answer.
//! - **Auth fast-fail.** When the keyring token is stale, `agy -p` falls
//!   back to interactive OAuth: it prints `Authentication required...` on
//!   stderr (verified @ 1.5.12), opens a browser, and waits 60 s for a
//!   sign-in before it exits 1. There is no flag to suppress this. The adapter
//!   watches **both stdout and stderr** for that line, force-kills
//!   immediately, and emits `AuthFailure`, bounding the wait. (The browser tab
//!   cannot be prevented; documented as a known limitation.)
//!
//! Ground-truth reference: `docs/research/archive/antigravity-cli-observed.md`.

pub mod account_usage;
#[cfg(target_os = "macos")]
mod command_shells;
pub mod config;
pub(crate) mod facets;
pub mod parser;
pub mod paths;
pub mod session_file;
pub mod skills;
mod stream;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use chrono::Utc;
use switchboard_core::{AgentId, AgentRecord, SessionLocator};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::adapter::{DispatchError, DispatchOptions, EventStream, HarnessAdapter};
use crate::events::{
    AdapterEvent, FailureKind, McpServerStatus, SessionInventory, SessionMetaSource, SkillEntry,
    TurnId, TurnOutcome,
};
use crate::subprocess::DrainEnd;

use parser::{
    AntigravityParserState, TranscriptRecord, first_error_line, is_auth_failure_line,
    record_to_live_events, record_to_live_events_with_encoding,
};

/// The binary name on PATH. Centralized so the adapter and the pre-adapter
/// binary probe agree on the name.
pub const BINARY_NAME: &str = "agy";

/// Authored auth-failure message for Antigravity. Reactive-auth posture:
/// the recovery is "sign in, then send again" — never "reload Switchboard"
/// (there's no proactive state to refresh). Used by every Antigravity auth
/// path (stdout fast-fail, `Error: authentication timed out`, etc.) so all
/// surfaces show the same actionable text.
const ANTIGRAVITY_AUTH_MESSAGE: &str =
    "Antigravity authentication required — run `agy` to authenticate";

/// Control-file names for the `fake_agy` test fixture binary, read from the
/// dispatch cwd. Defined in the library (not the bin) so the fixture binary
/// and the integration tests share one source of truth and can't drift.
/// Unused by production dispatch — `agy` ignores them.
pub const FAKE_AGY_SCRIPT_FILE: &str = ".fake_agy.json";
/// Append-only log of each `fake_agy` invocation's argv (one line per spawn),
/// so tests can assert what flags the adapter passed across dispatches (e.g.
/// `--conversation <healed-uuid>` on the post-fork resume).
pub const FAKE_AGY_INVOCATIONS_FILE: &str = ".fake_agy.invocations";

/// Poll interval for log-file UUID discovery and transcript tailing.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long the adapter goes on reading `agy`'s stdout and stderr once `agy`
/// has exited. Everything `agy` wrote is in the pipes by then, so this only
/// has to cover reading it; it exists for a process `agy` left behind that
/// keeps a pipe open, which would otherwise hold the turn until that process
/// exits. A running turn has no time limit: this starts only at confirmed
/// exit.
const POST_EXIT_LIMIT: Duration = Duration::from_secs(1);

/// Past [`POST_EXIT_LIMIT`], at most this much more is read from each pipe,
/// counting only what is read once the limit has passed. What `agy` wrote
/// before exiting fits in the pipe's buffer, which is far smaller, so
/// anything past this is a leftover process's output.
const POST_EXIT_DRAIN_CAP: usize = 1 << 20;

/// Post-exit drain attempts for the terminal answer. The in-loop poll already
/// catches the common case (the answer record lands before `agy` exits); this
/// only covers the narrow window where the terminal `PLANNER_RESPONSE` is
/// flushed just after exit. The answer text is now transcript-sourced and
/// load-bearing for every turn, so a generous-but-bounded retry keeps the
/// "no terminal answer → fail loud" classification from misfiring on flush lag.
/// `attempt 0` reads immediately; the rest are spaced `POLL_INTERVAL` apart.
const FINAL_DRAIN_ATTEMPTS: u32 = 6;

/// Value passed to `agy --print-timeout`, a whole-turn cap. `agy`'s own default
/// (`0`) is no limit, and `-p` waits for background commands, so a command that
/// never ends would hold the turn forever. At the cap `agy` ends the turn, kills
/// any background commands still running, and reports
/// `finished_reason: "print_timeout"`, which `classify_outcome` fails.
const PRINT_TIMEOUT: &str = "24h";

/// The levels `agy --effort` accepts (`agy --help`). Which of them a model takes
/// is per model (`desktop/src/lib/antigravityModels.json`); a level missing here
/// makes its turns show the whole announcement as the model and no effort.
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Verify a binary name is on PATH, mapping a miss to `BinaryNotFound`.
/// Used by [`AntigravityAdapter::probe`]; factored out so the negative-path
/// test can pass a synthetic name.
fn probe_binary_by_name(name: &str) -> Result<(), DispatchError> {
    crate::subprocess::probe_binary(std::path::Path::new(name))
}

/// Adapter for Antigravity (`agy -p`). See the module docstring for the
/// architecture (dual-source streaming, server-assigned UUID, process-exit
/// terminator). Constructed with `with_binary_and_home` in tests to inject a
/// fixture binary and a staged `$HOME`.
pub struct AntigravityAdapter {
    binary_path: PathBuf,
    home_dir_override: Option<PathBuf>,
    cached_version: OnceLock<String>,
}

impl AntigravityAdapter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            binary_path: PathBuf::from(BINARY_NAME),
            home_dir_override: None,
            cached_version: OnceLock::new(),
        }
    }

    pub fn with_binary_path(path: impl Into<PathBuf>) -> Self {
        Self {
            binary_path: path.into(),
            home_dir_override: None,
            cached_version: OnceLock::new(),
        }
    }

    pub fn with_binary_and_home(
        binary_path: impl Into<PathBuf>,
        home_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            binary_path: binary_path.into(),
            home_dir_override: Some(home_dir.into()),
            cached_version: OnceLock::new(),
        }
    }

    fn resolve_version(&self) -> String {
        self.cached_version
            .get_or_init(|| crate::subprocess::fetch_version(&self.binary_path).unwrap_or_default())
            .clone()
    }
}

impl Default for AntigravityAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HarnessAdapter for AntigravityAdapter {
    fn probe(&self) -> Result<(), DispatchError> {
        probe_binary_by_name(&self.binary_path.to_string_lossy())
    }

    fn version(&self) -> Option<String> {
        crate::subprocess::parse_cli_version(&self.resolve_version())
    }

    async fn dispatch(
        &self,
        agent: &AgentRecord,
        cwd: &Path,
        prompt: &str,
        turn_id: TurnId,
        options: DispatchOptions,
    ) -> Result<EventStream, DispatchError> {
        if prompt.trim().is_empty() {
            // `agy -p ""` exits 0 with "Error: empty prompt" — pre-validate
            // so the failure is a recognizable input error, not a turn that
            // silently produces nothing.
            return Err(DispatchError::InvalidPrompt(
                "prompt is empty or whitespace-only".to_owned(),
            ));
        }

        let binary = crate::subprocess::resolve_binary(&self.binary_path)?;
        let home_dir = resolve_home_dir(self.home_dir_override.as_deref());
        let harness_version = self.resolve_version();

        // Display-only registries, read fresh per dispatch (config can change
        // between turns). User scope only — `cwd` is passed for the future
        // workspace scope but unused by the loaders today.
        let mcp_servers = config::load_mcp_servers(&home_dir, cwd);
        let skills = skills::load_skills(&home_dir, cwd);

        // Resume target: the conversation UUID captured on a prior dispatch,
        // now carried on the agent's registry record (`session_locator`) and
        // passed in as dispatch input — like Claude. `None` is the
        // legitimate never-dispatched case; a `Codex` locator can't appear on
        // an Antigravity agent (the registry rejects the mismatch), so a
        // non-`Uuid` locator degrades to `None`.
        let resume_id = agent
            .session_locator
            .as_ref()
            .and_then(SessionLocator::as_uuid);

        let log_file_path = build_log_file_path(turn_id);
        let args = build_args(agent, prompt, cwd, resume_id, &log_file_path);

        let mut command = tokio::process::Command::new(&binary);
        command
            .args(&args)
            .current_dir(cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Null stdin is load-bearing here, not hygiene: `agy -p` has no stdin
            // timeout and hangs forever on an open stdin (see
            // docs/research/archive/antigravity-cli-observed.md).
            .stdin(Stdio::null())
            .kill_on_drop(true);
        crate::subprocess::apply_path_env(&mut command);
        // When a home override is set (tests), pass it to the child as `HOME`
        // so the conversation directory the child writes
        // (`$HOME/.gemini/antigravity-cli/brain/<uuid>/`) and the directory the
        // producer watches resolve to the *same* path. Without this they'd
        // diverge — the producer would watch the override while `agy` wrote to
        // the real `$HOME` — and capture would silently never bind. Production
        // never sets the override (`new()` reads the real `$HOME`), so this is
        // a no-op there.
        if let Some(home) = &self.home_dir_override {
            command.env("HOME", home);
        }
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command
            .spawn()
            .map_err(|e| crate::subprocess::map_spawn_error(e, cwd))?;

        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();

        tokio::spawn(run_producer(ProducerCtx {
            child,
            stdout,
            stderr,
            tx,
            turn_id,
            agent_id: agent.id,
            home_dir,
            resume_id,
            harness_version,
            mcp_servers,
            skills,
            prompt: prompt.to_owned(),
            log_file_path,
            cancel_token: options.cancel_token,
            #[cfg(test)]
            test_gates: TestGates::default(),
        }));

        Ok(Box::pin(UnboundedReceiverStream::new(rx)))
    }
}

fn resolve_home_dir(override_path: Option<&Path>) -> PathBuf {
    if let Some(path) = override_path {
        return path.to_owned();
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Build the `agy` invocation.
///
/// `--add-dir <cwd>` establishes the **workspace** so the model's file and
/// command tools operate in the project directory. This is load-bearing and
/// non-obvious: setting the child's `current_dir(cwd)` alone is *not* enough —
/// without `--add-dir`, `agy` reports "no active workspace set" and runs tools
/// against `$HOME` (verified live: a file written into the dispatch cwd is
/// invisible to the model, and `run_command` executes with `Cwd=$HOME`). Passed
/// on every dispatch (`agy` is one-shot, so the workspace must be re-established
/// each turn). `agy` also discovers a `.gemini/config/projects/<id>.json` from
/// the cwd regardless, but that "project" is distinct from the active workspace
/// the tools use — only `--add-dir` sets the latter.
///
/// `--dangerously-skip-permissions`: the bound cwd is
/// the user's own workspace, so per-tool approval prompts (which would block a
/// headless dispatch) must be auto-approved. Resume passes the captured UUID via
/// `--conversation`; first turn omits it and lets `agy` mint a new one.
///
/// `log_file` isolates this dispatch's CLI log so the no-answer-branch outcome
/// scan (and the conversation-id capture) read only this turn's output — never
/// another concurrent `agy`'s log.
///
/// `--output-format stream-json` turns on the structured control channel
/// (agy 1.1.8). It does **not** displace the transcript as the content source
/// — see the module doc for that split. What it adds is three things the
/// transcript cannot supply: the conversation id as a contractual field rather
/// than a scraped Google-internal log line, the terminal outcome with its own
/// error message, and — the reason it is load-bearing — tool failures, which
/// agy 1.1.19 omits from the transcript entirely.
///
/// `--disable-slash-commands` keeps a slash-leading message a *message*. Print
/// mode grew local slash-command handling (agy 1.1.9–1.1.12): a recognized
/// command is answered by the CLI itself without ever reaching the model —
/// `-p "/model"` prints a tab-separated row, spends no quota, and **creates no
/// conversation** (so the adapter has nothing to capture and the turn fails),
/// while an interactive-only one such as `-p "/clear"` exits 2. Unrecognized
/// commands and path-shaped text (`/tmp/...`) already fall through to the
/// model. A Switchboard send always targets the model, so we opt out wholesale.
/// Same tradeoff Claude takes (see `harness-behavior.md` §0): the harness's own
/// slash commands and skills are deliberately unreachable through the ordinary
/// composer, and would need an explicit command action to expose.
///
/// `--model` / `--effort` carry the agent's profile, sent on **every** dispatch
/// including resumes — probe-confirmed to override a conversation's prior model
/// mid-session while keeping its context, so one uniform per-turn path beats a
/// change-only special case (the same decision the other harnesses took, see
/// `harness-behavior.md` §3.3).
///
/// Both were unavailable until `agy` 1.1.x: `--model` now dispatches headlessly
/// *without* mutating Antigravity's own global `settings.json`, which was the
/// objection that ruled it out.
///
/// **`--effort` is never sent without `--model`.** Which levels are valid is a
/// property of the model — `agy` offers none at all with no model selected — so
/// an effort alone cannot be dispatched. The persistence boundary already
/// refuses to store that combination (`CoreError::EffortWithoutModel`); this
/// guard means even a record that reached us some other way cannot produce an
/// invocation the CLI would reject. The mirror case, a model whose axis
/// *requires* an effort, is deliberately left to `agy`: it rejects that
/// pre-dispatch, quota-free, naming the valid levels, and duplicating its model
/// catalog here to pre-empt that would give the catalog two sources of truth.
fn build_args(
    agent: &AgentRecord,
    prompt: &str,
    cwd: &Path,
    resume_id: Option<Uuid>,
    log_file: &Path,
) -> Vec<String> {
    let mut args = vec!["-p".to_owned(), transport_prompt(prompt)];
    args.push("--output-format".to_owned());
    args.push("stream-json".to_owned());
    args.push("--disable-slash-commands".to_owned());
    args.push("--add-dir".to_owned());
    args.push(cwd.to_string_lossy().into_owned());
    if let Some(uuid) = resume_id {
        args.push("--conversation".to_owned());
        args.push(uuid.to_string());
    }
    args.push("--dangerously-skip-permissions".to_owned());
    args.push("--print-timeout".to_owned());
    args.push(PRINT_TIMEOUT.to_owned());
    args.push("--log-file".to_owned());
    args.push(log_file.to_string_lossy().into_owned());
    if let Some(model) = agent.model.as_deref().filter(|m| !m.trim().is_empty()) {
        args.push("--model".to_owned());
        args.push(model.to_owned());
        if let Some(effort) = agent.effort.as_deref().filter(|e| !e.trim().is_empty()) {
            args.push("--effort".to_owned());
            args.push(effort.to_owned());
        }
    }
    args
}

/// Control signals recorded from `agy`'s stderr **as each line is drained**.
///
/// `agy` 1.1.x moved its diagnostics from stdout to stderr, so stderr now
/// carries two things the turn's outcome depends on: the `Authentication
/// required…` line (which must force-kill the process before its 60-second
/// sign-in wait) and the `Error:` line naming the real failure. Neither may be read
/// back from the bounded stderr *tail*: that buffer is capped at
/// [`crate::subprocess::STDERR_TAIL_CAPACITY`] and front-evicts, so a chatty
/// burst after either line would drop it permanently — reinstating exactly the
/// hang and the message-loss this adapter exists to prevent. Nothing bounds how
/// much `agy` prints around either line, so "observed stderr is quiet" is no
/// safety argument.
///
/// Both signals are therefore **sticky**: set once when first seen, never
/// recomputed. The tail keeps its original job — the human-readable fallback
/// message when nothing matched.
#[derive(Default)]
struct StderrSignals {
    /// Set when any drained line matches [`is_auth_failure_line`]. Read on the
    /// producer's poll tick to force-kill, and again post-exit as a backstop.
    auth_failed: std::sync::atomic::AtomicBool,
    /// First `Error:` line seen, kept for terminal classification.
    first_error: Mutex<Option<String>>,
}

impl StderrSignals {
    /// Per-line observer handed to the stderr drain. Runs on the drain task,
    /// and on the producer for lines it takes after stopping that task.
    fn observe(&self, line: &str) {
        if is_auth_failure_line(line) {
            self.auth_failed
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let trimmed = line.trim();
        if trimmed.starts_with("Error:")
            && let Ok(mut slot) = self.first_error.lock()
            && slot.is_none()
        {
            *slot = Some(trimmed.to_owned());
        }
    }

    fn auth_failed(&self) -> bool {
        self.auth_failed.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// A poisoned lock yields no line rather than propagating — stderr is a
    /// diagnostic channel and must never itself be what fails a turn.
    fn first_error(&self) -> Option<String> {
        self.first_error.lock().ok().and_then(|slot| slot.clone())
    }
}

/// One read of `agy`'s stdout.
#[derive(Debug)]
enum StdoutRead {
    Line(String),
    /// The pipe reached its end, or reading it failed.
    Ended,
    /// Past the post-exit limit: every line ready, and why reading stopped.
    Ready(crate::subprocess::ReadyLines),
}

/// The next line of stdout, waited for until the post-exit limit; past it,
/// every line that can be read without waiting, as the pipe's last read
/// ([`crate::subprocess::PipeLines::drain_ready`]). Lines `agy` wrote before
/// it exited are read however late this gets to them, and a process `agy`
/// left behind holding the pipe cannot hold the turn open. Cancel-safe, so a
/// read dropped here loses nothing.
async fn read_stdout(
    lines: &mut crate::subprocess::PipeLines<tokio::process::ChildStdout>,
    past_limit: bool,
) -> StdoutRead {
    if past_limit {
        return StdoutRead::Ready(lines.drain_ready(POST_EXIT_DRAIN_CAP));
    }
    match lines.next_line().await {
        Ok(Some(line)) => StdoutRead::Line(line),
        Ok(None) | Err(_) => StdoutRead::Ended,
    }
}

type AgyStderr = crate::subprocess::StderrDrain<tokio::process::ChildStderr>;

/// Wait for the stderr drain until `deadline`, the post-exit limit. Past it,
/// another process holds the pipe, one `agy` left behind or one that
/// inherited the pipe when it was started: the drain is stopped and
/// joined, never left running with the pipe, and every line already in the
/// pipe is then taken here, so none is lost to a drain the runtime had not
/// yet let read it. `task` is cleared once joined, so a call dropped part-way
/// (a Stop) can be made again.
async fn finish_stderr(
    task: &mut Option<tokio::task::JoinHandle<()>>,
    stderr: &AgyStderr,
    deadline: tokio::time::Instant,
    turn_id: TurnId,
    agent_id: AgentId,
) {
    if let Some(handle) = task.as_mut() {
        let joined = if let Ok(joined) = tokio::time::timeout_at(deadline, &mut *handle).await {
            joined
        } else {
            handle.abort();
            (&mut *handle).await
        };
        *task = None;
        if joined.is_ok() {
            return;
        }
    }
    match stderr.drain_ready(POST_EXIT_DRAIN_CAP).await {
        DrainEnd::PipeEnded | DrainEnd::Failed(_) => {}
        DrainEnd::WouldBlock => tracing::warn!(
            %turn_id, agent_id = %agent_id,
            "antigravity: stderr still open after agy exited; another process holds it (one \
             agy left behind, or one that inherited the pipe); stopped reading it"
        ),
        DrainEnd::CapReached => tracing::warn!(
            %turn_id, agent_id = %agent_id,
            "antigravity: a process agy left behind kept writing to stderr after agy exited; \
             stopped reading it"
        ),
    }
}

/// Stop `agy` and the processes it started. While `agy` runs, its group is
/// signalled through it ([`crate::subprocess::terminate_then_kill`]: SIGTERM,
/// a grace for `agy` to exit, SIGKILL), and on macOS the commands it runs on
/// terminals of their own, outside that group, are ended once it is gone
/// (`command_shells`). Once it has exited and been reaped, `child` no longer
/// knows its pid, so the group is signalled through the id saved at spawn:
/// SIGTERM, a short grace for the group to empty, SIGKILL. An `agy` that
/// exited on its own had waited for its commands, and they could no longer be
/// found by parent anyway. Any other process that moved itself out of the
/// group is beyond either; the post-exit limit still bounds the turn.
async fn stop_process_tree(
    child: &mut tokio::process::Child,
    leader: Option<u32>,
    turn_id: TurnId,
) {
    if let Some(agy) = child.id() {
        stop_running_agy(child, agy, turn_id).await;
    } else if let Some(leader) = leader {
        crate::subprocess::terminate_then_kill_group(leader).await;
    }
}

/// Kill a running `agy`'s group, recording the command shells under it and
/// the processes under them from just before the SIGTERM until it exits, then
/// end those still running. Ending them only once `agy` is gone keeps `agy`
/// from seeing its command die and acting on it while it shuts down.
#[cfg(target_os = "macos")]
async fn stop_running_agy(child: &mut tokio::process::Child, agy: u32, turn_id: TurnId) {
    let mut shells = command_shells::CommandShells::new(turn_id);
    shells.record(agy).await;
    crate::subprocess::terminate_then_kill_while(child, shells.keep_recording(agy)).await;
    shells.end(agy).await;
}

#[cfg(not(target_os = "macos"))]
async fn stop_running_agy(child: &mut tokio::process::Child, _agy: u32, _turn_id: TurnId) {
    crate::subprocess::terminate_then_kill(child).await;
}

/// The exact text handed to `agy -p` for a given dispatch prompt.
///
/// `agy` 1.1.18 started rejecting a prompt whose value is *exactly* a known
/// flag token — `-p "--sandbox"` (also `--model`, `--add-dir`, `-p`, `-c`, …)
/// exits 2 with `Error: -p took "--sandbox" as its prompt…` before any model
/// call. Anything else passes through: `--notaflag` and `--sandbox looks like
/// a flag` both reach the model, and the attached `-p=<value>` form does *not*
/// help (the check is on the value, not the parse). A single leading ASCII
/// space clears it without changing the message's meaning.
///
/// The guard is deliberately wider than the upstream rule — every `-` leading
/// prompt, not just exact flag tokens — because reproducing "is this one of
/// agy's flags" would mean maintaining a copy of agy's flag list that silently
/// rots on each CLI bump. A leading space is inert for ordinary dash-leading
/// text (a markdown bullet), so over-applying costs nothing.
///
/// **Why this can stay private, unlike Claude's `claude_transport_prompt`.**
/// Claude's session file records the dispatched text verbatim, so its journal
/// correlation has to re-derive the transport form. Antigravity's readers all
/// go through [`user_request_body`], which **trims** — and the correlation
/// needle is trimmed too — so the space cancels on both sides of every
/// comparison: `transcript_echoes_prompt` (the capture fallback) and the
/// journaled-send merge, which reads `Turn::User` text from the same trimmed
/// extraction. Nothing outside this module can observe the difference.
fn transport_prompt(prompt: &str) -> String {
    if prompt.starts_with('-') {
        format!(" {prompt}")
    } else {
        prompt.to_owned()
    }
}

/// Per-dispatch CLI log path under the system temp dir. `turn_id` is unique
/// per dispatch so concurrent agents can't collide; missing/unreadable later
/// degrades to the generic fallback (best-effort scan).
fn build_log_file_path(turn_id: TurnId) -> PathBuf {
    std::env::temp_dir().join(format!("switchboard-agy-{turn_id}.log"))
}

/// Arguments to [`run_producer`]. A struct rather than a long parameter list
/// (the producer already carries the adapter's worst clippy-arg-count).
struct ProducerCtx {
    child: tokio::process::Child,
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
    tx: tokio::sync::mpsc::UnboundedSender<AdapterEvent>,
    turn_id: TurnId,
    agent_id: AgentId,
    home_dir: PathBuf,
    resume_id: Option<Uuid>,
    harness_version: String,
    /// MCP-server registry resolved at dispatch time (display-only). Carried
    /// into the post-`TurnEnd` `SessionMeta` event.
    mcp_servers: Vec<McpServerStatus>,
    /// Skills registry (`<plugin>/<skill>` names) resolved at dispatch time.
    skills: Vec<String>,
    /// The dispatch prompt — used to correlate the captured conversation
    /// directory to *this* dispatch (its `USER_INPUT` record echoes the
    /// prompt), so concurrent same-cwd dispatches can't bind each other's
    /// conversation.
    prompt: String,
    /// Per-dispatch CLI log path. Passed to `agy` via `--log-file` so this
    /// turn's log is isolated; scanned on the no-answer branch for the
    /// underlying RPC error (the only place quota / network failures appear —
    /// `agy` exits 0 with empty stdout/stderr on them). Cleaned up best-effort
    /// after the scan.
    log_file_path: PathBuf,
    /// Fired by the dispatcher to cancel the turn. Watched as an arm of the
    /// producer's existing `select!`.
    cancel_token: CancellationToken,
    /// Points where a test holds the producer, so it can Stop the turn at
    /// exactly that moment.
    #[cfg(test)]
    test_gates: TestGates,
}

/// Where a test can hold [`run_producer`]: each gate, when set, signals that
/// the producer reached it and holds it there until the test releases it.
#[cfg(test)]
#[derive(Default)]
struct TestGates {
    /// Once `agy`'s exit is confirmed: it has been reaped, and the post-exit
    /// limit has started.
    exit_confirmed: Option<Arc<TestGate>>,
    /// As the wait for stderr after the read loop begins.
    stderr_wait: Option<Arc<TestGate>>,
}

#[cfg(test)]
#[derive(Default)]
struct TestGate {
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[cfg(test)]
impl TestGate {
    /// `notify_one` on both sides, so neither half of the handshake is lost
    /// to the other side not waiting yet.
    async fn hold(gate: Option<&Arc<Self>>) {
        if let Some(gate) = gate {
            gate.reached.notify_one();
            gate.release.notified().await;
        }
    }
}

/// Drive a single Antigravity turn to completion, emitting normalized
/// events. See the module docstring for the dual-source design. The loop
/// terminates on process exit (the authoritative turn boundary); outcome is
/// derived from the stdout error scan + whether the transcript recorded a
/// terminal answer.
#[allow(clippy::too_many_lines)]
async fn run_producer(ctx: ProducerCtx) {
    let ProducerCtx {
        mut child,
        stdout,
        stderr,
        tx,
        turn_id,
        agent_id,
        home_dir,
        resume_id,
        harness_version,
        mcp_servers,
        skills,
        prompt,
        log_file_path,
        cancel_token,
        #[cfg(test)]
        test_gates,
    } = ctx;
    // Saved before anything can reap `agy`: once it is reaped `child.id()` is
    // `None`, and a Stop then reaches what `agy` left in its group only
    // through this id.
    let leader = child.id();

    let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::with_capacity(
        crate::subprocess::STDERR_TAIL_CAPACITY,
    )));
    let stderr_signals = Arc::new(StderrSignals::default());
    let stderr = Arc::new(AgyStderr::new(
        stderr,
        agent_id,
        turn_id,
        Arc::clone(&stderr_tail),
        "antigravity",
        {
            let signals = Arc::clone(&stderr_signals);
            move |line| signals.observe(line)
        },
    ));
    let mut stderr_task = Some(tokio::spawn({
        let stderr = Arc::clone(&stderr);
        async move { stderr.run().await }
    }));

    let is_resume = resume_id.is_some();
    // A plain resume re-emits nothing: the locator already lives on the registry
    // record (it's how `resume_id` got here), so there's no new identity to
    // persist. The capture event fires only when the locator is newly learned
    // (first dispatch) or changes (fork-and-heal) — see the capture sites below.

    let spawn_time = SystemTime::now();
    let mut conversation_id = resume_id;
    let mut transcript_path =
        conversation_id.map(|u| paths::preferred_transcript_path(&home_dir, u));
    // Resume: skip records already on disk from prior turns so only the new
    // turn's records emit. First turn: cursor 0, transcript not yet created.
    let mut cursor = transcript_path
        .as_deref()
        .map_or(0, paths::complete_line_count);

    let mut parser_state = AntigravityParserState::default();
    let mut stdout_lines = crate::subprocess::PipeLines::new(stdout);
    let mut stdout_buf: Vec<String> = Vec::new();
    // Seed the carry-forward model from prior turns so an unchanged resume's
    // live `TurnEnd.model` matches the hydrator (Antigravity re-announces only
    // on change). This dispatch's drain overwrites it last-wins if this turn
    // announces a new model.
    // Announced model plus, where the display name carries one, its effort.
    let mut model: Option<(String, Option<String>)> = if is_resume {
        transcript_path
            .as_deref()
            .and_then(|p| seed_carry_forward_model(p, cursor))
    } else {
        None
    };
    let mut saw_terminal_answer = false;
    let mut saw_stdout_content = false;
    // Conversation id most recently announced by the stream's `init` event.
    // Distinct from `conversation_id`: on a resume that one is already set from
    // the registry locator, while this records what `agy` actually reported —
    // the two differing is a fork signal.
    let mut stream_conversation_id: Option<Uuid> = None;
    // Terminal payload from the stream, when one arrived. Absent for a run
    // that died before emitting `result`, which falls through to the
    // pre-stream classification chain unchanged.
    let mut stream_result: Option<stream::StreamResult> = None;
    let mut auth_failed = false;
    let mut ambiguous_capture = false;
    // Set post-loop when a required (re)capture could not locate the
    // conversation directory — the agent would be unresumable, so the turn
    // must fail loudly rather than silently complete on the stdout answer.
    let mut unresumable = false;
    let mut stdout_eof = false;
    // Set when cancellation fires: kill the group and end the stream with NO
    // terminal event (the dispatcher synthesizes `Cancelled`). Unlike the
    // stdout-draining adapters, Antigravity already uses `select!` to tail the
    // transcript on a tick — cancellation is just one more arm.
    let mut cancelled = false;
    let mut exit_status: Option<std::process::ExitStatus> = None;
    // One deadline for reading both pipes, set when the exit is confirmed
    // (see `POST_EXIT_LIMIT`).
    let mut exit_deadline: Option<tokio::time::Instant> = None;
    let mut past_limit = false;

    let mut poll = tokio::time::interval(POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    'turn: loop {
        tokio::select! {
            read = read_stdout(&mut stdout_lines, past_limit), if !stdout_eof => {
                let (lines, end) = match read {
                    StdoutRead::Line(line) => (vec![line], None),
                    StdoutRead::Ended => (Vec::new(), Some(DrainEnd::PipeEnded)),
                    StdoutRead::Ready(ready) => (ready.lines, Some(ready.end)),
                };
                for line in lines {
                    if is_auth_failure_line(&line) {
                        // The OAuth fallback has opened a browser and waits 60 s
                        // for a sign-in. The line arrives on stderr @ 1.5.12
                        // (the tick arm below); this arm covers stdout.
                        auth_failed = true;
                        break 'turn;
                    }
                    // Stream-json first; anything that is not a stream
                    // line falls through to the plain-text handlers below,
                    // so an auth or `Error:` line printed to stdout by an
                    // older or future `agy` is still caught.
                    if let Some(event) = stream::parse_line(&line) {
                        // Any parsed stream line proves the process is
                        // producing structured output — the liveness
                        // signal `classify_outcome` uses to tell
                        // output-without-a-readable-answer from silence.
                        saw_stdout_content = true;
                        match event {
                            stream::StreamEvent::Init { conversation_id: id } => {
                                // Primary capture. Contractual and
                                // immediate, where the log-line scrape is
                                // a Google-internal debug string; that and
                                // the filesystem watch remain as fallbacks
                                // if this ever stops arriving.
                                //
                                // A capture event is emitted **once**: on a
                                // resume the id is already known, and
                                // re-announcing it would read as a fork to
                                // the dispatcher sink. The id is still kept
                                // as a fork candidate — if a resume's
                                // conversation expired server-side, `agy`
                                // mints a fresh one, and this is the most
                                // direct evidence of the replacement.
                                // Whether a forked resume's `init` actually
                                // reports the *new* id is **unprobed**
                                // (forcing one needs a server-expired
                                // conversation), so the fork-heal path
                                // below only prefers this when it differs
                                // and otherwise falls through to the
                                // pre-existing log/filesystem correlation
                                // unchanged. Defensive, never depended on.
                                stream_conversation_id = Some(id);
                                if conversation_id.is_none() {
                                    conversation_id = Some(id);
                                    transcript_path =
                                        Some(paths::preferred_transcript_path(&home_dir, id));
                                    cursor = 0;
                                    emit_locator_captured(&tx, id);
                                }
                            }
                            stream::StreamEvent::ToolFailed { step_index, message } => {
                                // A rejected tool call. agy 1.1.19 wrote
                                // no transcript record for one, so this
                                // was its only trace; agy 1.4.2 also
                                // writes a `status:"ERROR"` result, which
                                // settles the step. Recorded, not paired:
                                // which tool it belongs to cannot be known
                                // until the transcript has caught up, so
                                // resolution happens at the final drain
                                // below, and the transcript's verdict
                                // stands whichever channel arrived first.
                                parser_state
                                    .record_stream_tool_failure(step_index, message);
                            }
                            stream::StreamEvent::Result(result) => {
                                stream_result = Some(result);
                            }
                            stream::StreamEvent::Ignored => {}
                        }
                        continue;
                    }
                    let trimmed = line.trim();
                    if trimmed.starts_with("Error:") || trimmed.starts_with("Warning:") {
                        stdout_buf.push(line);
                    } else if !trimmed.is_empty() {
                        // Normal drip text is **not** emitted as content: on a
                        // resume turn `agy` replays the whole conversation's
                        // prior answers to stdout, which would make each turn's
                        // bubble accumulate every earlier answer. The answer
                        // text comes from the transcript's per-turn
                        // `PLANNER_RESPONSE` record instead (see
                        // `record_to_live_events`). We still note that output
                        // appeared — a "produced output" signal `classify_outcome`
                        // uses to distinguish output-without-a-readable-answer
                        // (fail loud) from no-output. It is **not** a success
                        // signal: completion requires a transcript terminal answer.
                        saw_stdout_content = true;
                    }
                }
                match end {
                    None => {}
                    Some(DrainEnd::PipeEnded | DrainEnd::Failed(_)) => {
                        stdout_eof = true;
                    }
                    Some(DrainEnd::WouldBlock) => {
                        tracing::warn!(
                            %turn_id, agent_id = %agent_id, limit = ?POST_EXIT_LIMIT,
                            "antigravity: stdout still open after agy exited; another process \
                             holds it (one agy left behind, or one that inherited the pipe); \
                             stopped reading it"
                        );
                        stdout_eof = true;
                    }
                    Some(DrainEnd::CapReached) => {
                        tracing::warn!(
                            %turn_id, agent_id = %agent_id,
                            "antigravity: a process agy left behind kept writing to stdout \
                             after agy exited; stopped reading it"
                        );
                        stdout_eof = true;
                    }
                }
            }
            _ = poll.tick() => {
                // Mid-run auth watch on **stderr**, where `agy` prints the
                // `Authentication required…` line @ 1.5.12; without it the
                // turn waits out `agy`'s 60-second sign-in wait.
                //
                // The flag is set by the drain task the moment the line is
                // read, so unlike a scan of the bounded tail it cannot be lost
                // to eviction (see `StderrSignals`). The only cost is up to one
                // poll interval of latency, against a 60 s wait.
                if !auth_failed && stderr_signals.auth_failed() {
                    auth_failed = true;
                    break;
                }
                if conversation_id.is_none() {
                    match capture_conversation_id(&log_file_path, &home_dir, spawn_time, &prompt) {
                        CaptureOutcome::Bound(uuid) => {
                            conversation_id = Some(uuid);
                            transcript_path = Some(paths::preferred_transcript_path(&home_dir, uuid));
                            cursor = 0;
                            // First-turn capture: emit the locator so the
                            // dispatcher persists it to the registry. The
                            // persist is load-bearing (a lost locator leaves the
                            // agent unresumable) but its fatality now lives in
                            // the dispatcher sink, not here.
                            emit_locator_captured(&tx, uuid);
                        }
                        CaptureOutcome::Ambiguous => ambiguous_capture = true,
                        CaptureOutcome::NotYet => {}
                    }
                }
                if let Some(path) = &transcript_path {
                    drain_transcript(
                        path,
                        &mut cursor,
                        turn_id,
                        &mut parser_state,
                        &mut saw_terminal_answer,
                        &mut model,
                        &tx,
                    );
                }
                if let Some(uuid) = conversation_id
                    && maybe_upgrade_transcript_path(
                        &mut transcript_path,
                        &home_dir,
                        uuid,
                        cursor,
                    )
                    && let Some(path) = &transcript_path
                {
                    // The full file may already have records beyond the compact
                    // cursor. Drain them immediately rather than waiting for the
                    // next poll after the one-way handoff.
                    drain_transcript(
                        path,
                        &mut cursor,
                        turn_id,
                        &mut parser_state,
                        &mut saw_terminal_answer,
                        &mut model,
                        &tx,
                    );
                }
                if exit_status.is_none()
                    && let Ok(Some(status)) = child.try_wait()
                {
                    exit_status = Some(status);
                    exit_deadline = Some(tokio::time::Instant::now() + POST_EXIT_LIMIT);
                    #[cfg(test)]
                    TestGate::hold(test_gates.exit_confirmed.as_ref()).await;
                }
            }
            () = tokio::time::sleep_until(exit_deadline.unwrap_or_else(tokio::time::Instant::now)),
                if exit_deadline.is_some() && !past_limit && !stdout_eof =>
            {
                // From here stdout is read only as far as it can be without
                // waiting (`read_stdout`).
                past_limit = true;
            }
            () = cancel_token.cancelled() => {
                // Cancellation: break the loop and let the post-loop
                // `if cancelled` handler kill the group and end the stream with
                // NO terminal event (the dispatcher synthesizes `Cancelled`).
                cancelled = true;
                break;
            }
        }

        // Abort paths: stop immediately and force-kill below.
        if auth_failed || ambiguous_capture {
            break;
        }
        // Terminator: the process has exited AND stdout drained — reached its
        // end, or was read as far as it could be past `POST_EXIT_LIMIT`. The
        // transcript is fully flushed by now; a final drain happens below.
        //
        // A first turn whose conversation id has not appeared ends here too,
        // not at the exit alone: the stream's `init` line names the
        // conversation, and a fast `agy` can exit before the line is read, so
        // stopping at the exit would leave it unread in the pipe and send the
        // post-loop recapture looking for an id the stream already gave.
        //
        // A process `agy` left behind after a normal exit is not killed: it
        // may be one the user wanted, such as a server a command started.
        // Once this adapter stops reading, that process's later writes to
        // the pipe fail, or raise SIGPIPE in it.
        //
        // **No wall-clock capture deadline**: the terminators are process exit
        // (a real event) plus cancellation — the *same* terminators the
        // Claude/Codex producers use; none of them has a capture/run timeout
        // and the dispatcher has no turn deadline (an old 5s deadline here
        // actively false-failed healthy ~10s cold starts). `POST_EXIT_LIMIT`
        // is not one: it starts only once the exit is confirmed. The residual
        // gap — an `agy` that spawns, emits nothing, and never exits pins the
        // turn until manual cancel — is systemic across all adapters; an
        // automatic backstop for a zero-output wedge, if ever wanted, belongs
        // in the dispatcher for every adapter, not as an Antigravity-only
        // timeout that would reintroduce the cold-start false-fail.
        if stdout_eof && exit_status.is_some() {
            break;
        }
    }

    if cancelled {
        // Cancellation path: kill the group and end the stream with NO
        // terminal event (the dispatcher synthesizes `Cancelled`). Skip the
        // post-exit recapture / `classify_outcome` / `TurnEnd` / `SessionMeta`
        // below. Kill before awaiting the stderr drain — a parked subprocess
        // holds stderr open.
        stop_process_tree(&mut child, leader, turn_id).await;
        let deadline = *exit_deadline.get_or_insert(tokio::time::Instant::now() + POST_EXIT_LIMIT);
        finish_stderr(&mut stderr_task, &stderr, deadline, turn_id, agent_id).await;
        let _ = std::fs::remove_file(&log_file_path);
        return;
    }

    // Force-kill if we broke out while the child may still be running (auth
    // fast-fail, or an ambiguous capture). The kill reaps the child itself, so
    // no trailing `wait`.
    if exit_status.is_none() {
        stop_process_tree(&mut child, leader, turn_id).await;
    }
    // Drain stderr before scanning it for the resume-not-found signal below,
    // within the same deadline as stdout. A Stop that arrives meanwhile still
    // reaches the group, and ends the turn as cancelled, as in the loop.
    let deadline = *exit_deadline.get_or_insert(tokio::time::Instant::now() + POST_EXIT_LIMIT);
    #[cfg(test)]
    TestGate::hold(test_gates.stderr_wait.as_ref()).await;
    let stopped = tokio::select! {
        biased;
        () = cancel_token.cancelled() => true,
        () = finish_stderr(&mut stderr_task, &stderr, deadline, turn_id, agent_id) => false,
    };
    if stopped {
        stop_process_tree(&mut child, leader, turn_id).await;
        finish_stderr(&mut stderr_task, &stderr, deadline, turn_id, agent_id).await;
        let _ = std::fs::remove_file(&log_file_path);
        return;
    }

    // Post-exit (re)capture. Handles two cases the in-loop polling can miss,
    // both now that the process is reaped and the transcript is fully flushed:
    //
    // 1. **First-turn missed capture** — a very fast turn can break on
    //    `stdout_eof && exited` before a correlate tick ran. Without this the
    //    UUID is never persisted and the agent is silently unresumable.
    // 2. **Stale-resume fork-and-heal** (agy before 1.5.20) — when a resume's
    //    `--conversation` UUID no longer exists, `agy` prints "conversation not
    //    found", mints a *fresh* conversation under a new `brain/<uuid>/`, and
    //    answers. The in-loop tail was pointed at the stale dir (no records),
    //    so we re-correlate the new dir (the stale one is filtered by the
    //    spawn-time window), persist it (so future turns continue the healed
    //    conversation), and re-point the transcript so the final drain
    //    surfaces this turn's tools/thinking.
    //
    // Prior context is genuinely lost on the fork (the server forgot it); we
    // log loudly. Surfacing that to the user would need a non-fatal warning
    // event the wire vocabulary doesn't have — out of scope here. The turn
    // still completed (a real answer streamed), so it is not failed.
    //
    // agy 1.5.20 and later refuse such a resume instead of forking, and a
    // refusal must not reach the recapture: no conversation was made, so the
    // brain-dir fallback could only bind another dispatch's conversation.
    let resume_refused = stream_result.as_ref().is_some_and(|result| {
        !result.succeeded
            && result
                .error
                .as_deref()
                .and_then(refused_conversation)
                .is_some()
    });
    let resume_forked =
        is_resume && !resume_refused && conversation_not_found(&stdout_buf, &stderr_tail);
    // On a confirmed fork, prefer the id the control stream itself reported
    // when it differs from the one we resumed — that is a direct statement of
    // the replacement, where the fallbacks below infer it from a
    // Google-internal log string or by matching prompt text against
    // directories. Falls through untouched when the stream said nothing, or
    // echoed the id we passed (the unprobed case).
    let streamed_fork = resume_forked
        .then_some(stream_conversation_id)
        .flatten()
        .filter(|id| Some(*id) != resume_id);
    if let Some(uuid) = streamed_fork {
        tracing::warn!(
            %turn_id, agent_id = %agent_id, new_conversation = %uuid,
            "antigravity: resumed conversation no longer exists server-side; agy forked a \
             fresh conversation (id from the control stream). Healing the registry locator \
             to the new id; this turn's prior context was lost."
        );
        transcript_path = Some(paths::preferred_transcript_path(&home_dir, uuid));
        cursor = 0;
        emit_locator_captured(&tx, uuid);
    } else if conversation_id.is_none() || resume_forked {
        match capture_conversation_id(&log_file_path, &home_dir, spawn_time, &prompt) {
            CaptureOutcome::Bound(uuid) => {
                if resume_forked {
                    tracing::warn!(
                        %turn_id, agent_id = %agent_id, new_conversation = %uuid,
                        "antigravity: resumed conversation no longer exists server-side; \
                         agy forked a fresh conversation. Healing the registry locator to the \
                         new id; this turn's prior context was lost."
                    );
                }
                // Only `transcript_path` (for the final drain) and the emitted
                // locator matter from here — `conversation_id` itself isn't read
                // again, so it isn't reassigned. Emit the (possibly forked) id so
                // the dispatcher heals the registry locator; the next turn then
                // resumes the new conversation instead of re-forking the stale
                // one every turn.
                transcript_path = Some(paths::preferred_transcript_path(&home_dir, uuid));
                cursor = 0;
                emit_locator_captured(&tx, uuid);
            }
            CaptureOutcome::Ambiguous => ambiguous_capture = true,
            CaptureOutcome::NotYet => {
                // Recapture was required (first turn never bound, or a resume
                // forked) but neither the log file nor the brain-dir fallback
                // yielded this dispatch's conversation id — most likely the
                // `Created conversation <uuid>` log line moved *and* the
                // `.system_generated/` transcript path changed (or `agy` didn't
                // echo the prompt verbatim). The agent can't be made resumable;
                // fail loud rather than silently complete on the stdout answer
                // (which would leave it amnesiac every turn).
                unresumable = true;
                tracing::warn!(
                    %turn_id, agent_id = %agent_id, resume_forked,
                    "antigravity: produced output but could not identify the conversation \
                     (no id in the CLI log, no matching brain dir); the agent cannot be resumed"
                );
            }
        }
    }

    // Final transcript drain: catch records flushed between the last poll tick
    // and process exit, on the (possibly just re-pointed) transcript. The
    // answer text is transcript-sourced now (stdout replays history on resume),
    // so this read is load-bearing for every turn's visible content — retry it
    // a bounded number of times to cover the window where `agy` flushes the
    // terminal record just after exiting. Stop as soon as the answer lands, or
    // if no output appeared at all (nothing to wait for).
    if transcript_path.is_some() {
        for attempt in 0..FINAL_DRAIN_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(POLL_INTERVAL).await;
            }
            if let Some(path) = &transcript_path {
                drain_transcript(
                    path,
                    &mut cursor,
                    turn_id,
                    &mut parser_state,
                    &mut saw_terminal_answer,
                    &mut model,
                    &tx,
                );
            }
            if let Some(uuid) = conversation_id
                && !resume_forked
                && maybe_upgrade_transcript_path(&mut transcript_path, &home_dir, uuid, cursor)
                && let Some(path) = &transcript_path
            {
                drain_transcript(
                    path,
                    &mut cursor,
                    turn_id,
                    &mut parser_state,
                    &mut saw_terminal_answer,
                    &mut model,
                    &tx,
                );
            }
            if saw_terminal_answer || !saw_stdout_content {
                break;
            }
        }
    }
    // Final drain complete: the process has exited and the transcript is fully
    // flushed, so anything still pending has no result and did not succeed.
    // This is the only point where attributing the stream's tool failures is
    // sound — see `AntigravityParserState::close_pending_tools` for why nothing
    // is paired earlier. Emitting here means a failed tool flips from running
    // to failed at turn end rather than mid-turn; that latency is the price of
    // never showing the failure on the wrong tool.
    let closed = parser_state.close_pending_tools(turn_id);
    for event in closed.events {
        let _ = tx.send(event);
    }
    if !closed.unattributed.is_empty() {
        // Ambiguous attribution: the tools are still closed as failed above
        // (no spinner survives), but their harness messages could not be tied
        // to a specific call, so they are surfaced here rather than guessed
        // onto one.
        tracing::warn!(
            %turn_id,
            agent_id = %agent_id,
            messages = ?closed.unattributed,
            "antigravity: stream reported tool failures that could not be attributed to a \
             specific tool call; affected tools closed as failed with authored copy"
        );
    }

    let unmatched_tool_result_steps = parser_state.unmatched_tool_result_steps();
    if !unmatched_tool_result_steps.is_empty() {
        tracing::warn!(
            %turn_id,
            agent_id = %agent_id,
            unmatched_steps = ?unmatched_tool_result_steps,
            "antigravity: transcript had tool result records that never matched a tool call"
        );
    }
    if !closed.contradicted.is_empty() {
        // A failed tool step is reported on both channels: the stream's
        // `state:"ERROR"` and the transcript's result record. The transcript
        // owns the displayed result, so when it reads as a success here the
        // row shows a success and this warning is the only trace. It most
        // likely means `agy` wrote the failure in a shape
        // `TranscriptRecord::tool_result_failure` does not read; the other
        // cause is the two channels numbering steps differently.
        tracing::warn!(
            %turn_id,
            agent_id = %agent_id,
            failures = ?closed.contradicted,
            "antigravity: stream reported tool failures for steps the transcript recorded as \
             successes; showing the transcript's result"
        );
    }

    // Scan the per-dispatch CLI log only when the turn produced no answer —
    // a successful turn has nothing in the log we'd want to surface. Best-
    // effort: an unreadable / missing log falls back to the generic message.
    // Load-bearing gate: `find_rpc_error_marker` matches broadly (any
    // `(code N)` status line), so this scan MUST stay gated on
    // `!saw_terminal_answer` — otherwise a stray log match could fail a turn
    // that actually produced an answer. Preserve this ordering if refactored.
    let log_error = if saw_terminal_answer {
        None
    } else {
        scan_agy_log_for_error(&log_file_path)
    };
    // Per-dispatch log cleanup. Best-effort — leaving a few KB temp file
    // around isn't load-bearing, but normal operation shouldn't leak.
    let _ = std::fs::remove_file(&log_file_path);
    let outcome = classify_outcome(
        &OutcomeSignals {
            auth_failed,
            ambiguous_capture,
            unresumable,
            saw_terminal_answer,
            saw_stdout_content,
            log_error,
        },
        &stdout_buf,
        stream_result.as_ref(),
        stderr_signals.auth_failed(),
        stderr_signals.first_error(),
        &stderr_tail,
    );
    let _ = tx.send(AdapterEvent::TurnEnd {
        turn_id,
        outcome,
        ended_at: Utc::now(),
        usage: None,
        // Antigravity reports no token/window data — nothing to persist.
        context_window_source: None,
        stable_message_id: None,
        first_message_id: None,
        spend: None,
        // Per-turn model and effort: this dispatch's announcement if any, else
        // the carry-forward seeded from prior turns on resume — so an unchanged
        // resume's footer matches the hydrator live, not only on reopen. `None`
        // only when no announcement has ever appeared (a truncated attach).
        // Antigravity announces the two as one display name; the effort is
        // split off only when the parenthetical names a real level, since for
        // several models it is part of the name (see `split_announced_model`).
        model: model.as_ref().map(|(name, _)| name.clone()),
        effort: model.as_ref().and_then(|(_, effort)| effort.clone()),
    });

    // Post-terminal SessionMeta (mirrors Codex's enrichment ordering: flows
    // between TurnEnd and AgentIdle). Model is the dispatch's announcement or
    // the resume seed; empty only when no announcement has ever appeared — the
    // reducer's empty-model-keeps-prior rule still covers that edge so the
    // sidebar isn't blanked. MCP / skills are the display-only registries
    // loaded at dispatch time.
    let _ = tx.send(AdapterEvent::SessionMeta {
        agent_id,
        model: model.map(|(name, _)| name).unwrap_or_default(),
        harness_version,
        inventory: SessionInventory {
            mcp_servers: Some(mcp_servers),
            skills: Some(skills.into_iter().map(SkillEntry::from_name).collect()),
            // Antigravity announces no tools, agents, plugins, memory paths,
            // commands, allowlist or run settings — `None`, not empty, so the
            // card draws no section rather than an authoritative zero.
            ..SessionInventory::default()
        },
        raw: serde_json::Value::Null,
        // Both lists come from the config loaders, which re-read on every load
        // — nothing here needs caching for restart continuity.
        source: SessionMetaSource::SessionFileBacked,
    });
}

/// Read records appended past `*cursor`, emit their live events, advance the
/// cursor, and update the terminal-answer / model side-channels. Shared
/// between the poll-tick tail and the post-exit final drain.
fn drain_transcript(
    path: &Path,
    cursor: &mut usize,
    turn_id: TurnId,
    parser_state: &mut AntigravityParserState,
    saw_terminal_answer: &mut bool,
    model: &mut Option<(String, Option<String>)>,
    tx: &tokio::sync::mpsc::UnboundedSender<AdapterEvent>,
) {
    let full_transcript = paths::is_full_transcript_path(path);
    let (records, new_cursor) = read_records_past_cursor(path, *cursor);
    *cursor = new_cursor;
    for rec in &records {
        if rec.is_terminal_answer() {
            *saw_terminal_answer = true;
        }
        // Last-wins: a new announcement this turn overwrites the resume seed
        // (and any earlier announcement in the same drain).
        if let Some(announced) = extract_model_from_record(rec) {
            *model = Some(announced);
        }
        let events = if full_transcript {
            record_to_live_events_with_encoding(
                rec,
                turn_id,
                parser_state,
                facets::ArgumentEncoding::Native,
            )
        } else {
            record_to_live_events(rec, turn_id, parser_state)
        };
        for event in events {
            let _ = tx.send(event);
        }
    }
}

/// Upgrade a compact live tail only after the full transcript has reached the
/// current cursor. The files share an observed record order, so preserving the
/// cursor then emits neither duplicates nor gaps. The handoff is one-way: once
/// full is active, temporary write lag never flips the parser's arg encoding.
fn maybe_upgrade_transcript_path(
    current: &mut Option<PathBuf>,
    home_dir: &Path,
    conversation_id: Uuid,
    cursor: usize,
) -> bool {
    let Some(path) = current.as_ref() else {
        return false;
    };
    if paths::is_full_transcript_path(path) {
        return false;
    }
    let Some(full) = paths::caught_up_full_transcript_path(home_dir, conversation_id, cursor)
    else {
        return false;
    };
    *current = Some(full);
    true
}

/// Emit the captured conversation UUID as a normalized capture event. The
/// dispatcher persists it to the running turn's agent registry record
/// (load-bearing — a persist failure fails the turn). Emitted only when the
/// locator is newly learned (first dispatch) or changes (fork-and-heal), never
/// on a plain resume.
fn emit_locator_captured(tx: &tokio::sync::mpsc::UnboundedSender<AdapterEvent>, uuid: Uuid) {
    let _ = tx.send(AdapterEvent::SessionLocatorCaptured {
        locator: SessionLocator::Uuid(uuid),
    });
}

/// Outcome of correlating a freshly-spawned dispatch to its conversation
/// directory.
#[derive(Debug)]
enum CaptureOutcome {
    /// The conversation id isn't readable yet — neither in the CLI log nor (in
    /// the fallback) a matching brain dir. Keep polling; the child may not have
    /// logged it yet.
    NotYet,
    /// The conversation id for this dispatch (from the log, or unambiguously
    /// from the brain-dir fallback).
    Bound(Uuid),
    /// **Fallback path only.** Two or more in-window conversations echo this
    /// prompt (e.g. identical concurrent prompts in the same cwd). Binding
    /// either would risk attaching to the wrong conversation, so fail loud
    /// instead of guessing. The primary log-file path can't produce this — the
    /// id is read from this dispatch's own private log.
    Ambiguous,
}

/// Capture this dispatch's server-assigned conversation id.
///
/// **Primary: read it from `agy`'s own log file.** `agy` mints the
/// conversation server-side and logs the id to the `--log-file` we passed
/// (unique per dispatch). Reading it from *our* log is deterministic, lands in
/// ~seconds regardless of server-response/cold-start latency, and is immune to
/// cross-attribution: a concurrent or background `agy` writes its *own* log,
/// never ours, so there is no shared-resource race and no "two identical
/// prompts" ambiguity. This replaced a filesystem race that watched the shared
/// `brain/` dir and matched the prompt — which both raced the (slow, ~10s on a
/// cold start) transcript write and could collide on identical concurrent
/// prompts.
///
/// **Fallback: the prompt-correlation watch.** If the log yields nothing — the
/// `Created conversation <uuid>` line is a Google-internal debug string that
/// could move on a CLI bump — degrade to [`correlate_conversation_dir`] so
/// turns keep working (with the older concurrency caveat) instead of
/// hard-failing every turn. A CLI bump that moves the log line is caught by the
/// live test before users see it.
fn capture_conversation_id(
    log_path: &Path,
    home_dir: &Path,
    since: SystemTime,
    prompt: &str,
) -> CaptureOutcome {
    if let Some(uuid) = conversation_id_from_log(log_path) {
        return CaptureOutcome::Bound(uuid);
    }
    correlate_conversation_dir(home_dir, since, prompt)
}

/// The conversation id `agy` recorded in this dispatch's private CLI log.
///
/// `agy` logs the id it uses, e.g. (real `agy` 1.0.3, glog format):
/// - `… server.go:755] Created conversation <uuid>` — a freshly minted one
/// - `… printmode.go:130] Print mode: conversation=<uuid>, sending message` —
///   the one the message is actually sent to (first turn, resume, or the new
///   id after a fork-and-heal).
///
/// We key on either marker and return the **last** id seen, so a fork's fresh
/// conversation (logged after the stale resume id) wins. Matching is anchored
/// to the marker text — `conversationID="…"` (the unused "starting" line) does
/// not contain `conversation=` and so never false-matches.
fn conversation_id_from_log(log_path: &Path) -> Option<Uuid> {
    let content = std::fs::read_to_string(log_path).ok()?;
    let mut found: Option<Uuid> = None;
    for line in content.lines() {
        for marker in ["Created conversation ", "conversation="] {
            if let Some((_, rest)) = line.split_once(marker)
                && let Some(uuid) = uuid_prefix(rest)
            {
                found = Some(uuid);
            }
        }
    }
    found
}

/// Parse a UUID from the start of `s` — the 36-char canonical form, however it
/// is delimited afterward (`,`, space, `"`, end-of-line).
fn uuid_prefix(s: &str) -> Option<Uuid> {
    let token: String = s.chars().take(36).collect();
    Uuid::parse_str(&token).ok()
}

/// Correlate this dispatch to its server-assigned conversation by matching
/// the prompt against candidate transcripts.
///
/// `agy` mints the conversation UUID server-side and creates
/// `brain/<uuid>/`; we can't pre-mint or pass it in. Picking "newest dir" is
/// unsafe under Switchboard's concurrent multi-agent model — two same-cwd
/// dispatches could bind each other's conversation. Instead we read each
/// recent candidate's transcript and bind the one whose `USER_INPUT` echoes
/// *this* dispatch's prompt. Candidates are also mtime-windowed (created
/// at/after spawn, with slack for clock granularity) so a stale conversation
/// that happens to share prompt text can't false-match.
fn correlate_conversation_dir(home_dir: &Path, since: SystemTime, prompt: &str) -> CaptureOutcome {
    let Ok(entries) = std::fs::read_dir(paths::brain_root(home_dir)) else {
        return CaptureOutcome::NotYet;
    };
    let mut matches: Vec<Uuid> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(uuid) = entry
            .file_name()
            .to_str()
            .and_then(|n| Uuid::parse_str(n).ok())
        else {
            continue;
        };
        let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        // Slack: a dir created microseconds before our captured `since`
        // (clock granularity) should still count.
        if mtime + Duration::from_millis(500) < since {
            continue;
        }
        if transcript_echoes_prompt(&paths::preferred_transcript_path(home_dir, uuid), prompt) {
            matches.push(uuid);
        }
    }
    match matches.len() {
        0 => CaptureOutcome::NotYet,
        1 => CaptureOutcome::Bound(matches[0]),
        _ => CaptureOutcome::Ambiguous,
    }
}

/// True if the transcript has a `USER_INPUT` record whose `<USER_REQUEST>`
/// body **exactly equals** `prompt` (surrounding whitespace trimmed).
///
/// Exact-match, not substring: `agy` embeds the prompt verbatim between
/// `<USER_REQUEST>` and `</USER_REQUEST>`, and a substring check would
/// mis-correlate when one concurrent dispatch's prompt is a substring of
/// another's (e.g. "summarize" vs "summarize the file") — reopening the
/// wrong-binding hole this correlation exists to close.
///
/// **Load-bearing assumption: `agy` echoes the dispatched prompt verbatim.**
/// Capture is now fatal on a miss (a failed correlation → `unresumable` →
/// the turn fails), so if `agy` ever reformats the prompt (reindents
/// multi-line text, escapes, truncates) every turn of every Antigravity
/// agent would fail. The verbatim assumption is verified for non-trivial
/// prompts by the `live_antigravity_adversarial_prompt_*` live test (a
/// multi-line / quoted / unicode prompt that only completes if correlation
/// matched). If that test ever shows reformatting, the fix is to compare on
/// whitespace-normalized bodies (still fail-safe for concurrency: prompts
/// differing only in whitespace collapse to `Ambiguous`, never a wrong
/// bind) — do that only with evidence, not speculatively.
fn transcript_echoes_prompt(path: &Path, prompt: &str) -> bool {
    let needle = prompt.trim();
    if needle.is_empty() {
        return false;
    }
    let (records, _) = read_records_past_cursor(path, 0);
    records.iter().any(|rec| {
        rec.record_type == "USER_INPUT"
            && rec
                .content
                .as_deref()
                .and_then(user_request_body)
                .is_some_and(|body| body == needle)
    })
}

/// Extract the text between `<USER_REQUEST>` and `</USER_REQUEST>` (trimmed)
/// from a `USER_INPUT` record's content envelope. `None` if the markers are
/// absent.
fn user_request_body(content: &str) -> Option<&str> {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    let start = content.find(OPEN)? + OPEN.len();
    let rest = &content[start..];
    let end = rest.find(CLOSE)?;
    Some(rest[..end].trim())
}

/// Read complete (newline-terminated) lines past `cursor` line index, parse
/// each into a [`TranscriptRecord`], and return the records plus the new
/// cursor (total complete-line count). A trailing line not yet terminated by
/// `\n` is treated as a partial write and excluded — it'll be picked up once
/// `agy` finishes writing it. Per-line parse failures are logged and skipped
/// (the `type` vocabulary grows; we don't fail the turn on an unknown shape).
fn read_records_past_cursor(path: &Path, cursor: usize) -> (Vec<TranscriptRecord>, usize) {
    let Ok(content) = std::fs::read_to_string(path) else {
        return (Vec::new(), cursor);
    };
    // Only consider content up to the last newline (complete lines).
    let complete = match content.rfind('\n') {
        Some(idx) => &content[..=idx],
        None => return (Vec::new(), cursor),
    };
    let lines: Vec<&str> = complete.lines().collect();
    let total = lines.len();
    if total <= cursor {
        return (Vec::new(), total);
    }
    let mut records = Vec::new();
    for line in &lines[cursor..] {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<TranscriptRecord>(line) {
            Ok(rec) => records.push(rec),
            Err(e) => {
                tracing::debug!(error = %e, "antigravity: skipping unparseable transcript line");
            }
        }
    }
    (records, total)
}

/// Seed the live carry-forward model on **resume**: fold `extract_model_from_record`
/// last-wins over the records that predate this dispatch (the first `cursor`
/// complete lines — the same boundary [`read_records_past_cursor`] advances
/// from). Antigravity only re-announces the model when it *changes*, so an
/// unchanged resume's own records carry no announcement; without this seed the
/// live `TurnEnd.model` would be `None` until reopen, disagreeing with the
/// hydrator (which walks the same prefix). Bounding by `cursor` keeps live and
/// hydrate reading the identical prefix, so they yield byte-identical models.
/// `None` when no prior announcement exists (e.g. a truncated attach) — which
/// already matches the hydrator. This dispatch's own drain overwrites it
/// last-wins if a new announcement appears this turn.
fn seed_carry_forward_model(path: &Path, cursor: usize) -> Option<(String, Option<String>)> {
    let content = std::fs::read_to_string(path).ok()?;
    let complete = &content[..=content.rfind('\n')?];
    let mut model = None;
    for line in complete.lines().take(cursor) {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<TranscriptRecord>(line)
            && let Some(announced) = extract_model_from_record(&rec)
        {
            model = Some(announced);
        }
    }
    model
}

/// Best-effort model extraction from a `USER_INPUT` record's
/// `<USER_SETTINGS_CHANGE>` envelope, e.g. "...changed setting
/// `Model Selection` from None to Gemini 3.5 Flash (High). ...".
///
/// **The envelope only appears when the selection changed** — which includes
/// the first turn of a fresh conversation (None → default is recorded), but
/// **not** resume turns where the model is unchanged. So the common resume
/// path yields `None` (empty model), not just parse failures. That's why the
/// emission path relies on the reducer's empty-model-keeps-prior rule rather
/// than treating empty as authoritative. This string parse is also fragile
/// to any rewording/localization of that sentence; it degrades to `None`
/// (display-only, no dispatch impact). Prefer a structured source if one
/// ever surfaces.
fn extract_model_from_record(rec: &TranscriptRecord) -> Option<(String, Option<String>)> {
    if rec.record_type != "USER_INPUT" {
        return None;
    }
    let content = rec.content.as_deref()?;
    let after = content.split("Model Selection` from ").nth(1)?;
    let to = after.split(" to ").nth(1)?;
    // Trim, in order: a trailing newline, the closing envelope tag, and the
    // sentence boundary. Splitting on ". " (period+space) — not bare "." —
    // keeps version numbers like "3.5" intact.
    //
    // The envelope tag is cut explicitly. It used to fall out for free from a
    // `split(" (")` that discarded everything after the parenthetical; now that
    // the parenthetical is parsed rather than dropped, nothing else would strip
    // a `(High).</USER_SETTINGS_CHANGE>` tail.
    let raw = to.split('\n').next().unwrap_or(to);
    let raw = raw.split("</USER_SETTINGS_CHANGE>").next().unwrap_or(raw);
    let raw = raw.split(". ").next().unwrap_or(raw);
    let raw = raw.trim().trim_end_matches('.').trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("None") {
        return None;
    }
    Some(split_announced_model(raw))
}

/// Split an announced display name into its model and, where the parenthetical
/// names one, its effort level.
///
/// Antigravity announces `Gemini 4 Neon (XHigh)`: model and effort in one
/// string. Only a parenthetical that names one of the levels `--effort` accepts
/// is split off; any other stays part of the name, because for some models it
/// *is* the name (`Claude Sonnet 4.6 (Thinking)`, `Orchestrator (Neon)`).
fn split_announced_model(display: &str) -> (String, Option<String>) {
    let Some((name, tail)) = display.rsplit_once(" (") else {
        return (display.to_owned(), None);
    };
    let Some(inner) = tail.strip_suffix(')') else {
        return (display.to_owned(), None);
    };
    let level = inner.trim().to_ascii_lowercase();
    if EFFORT_LEVELS.contains(&level.as_str()) {
        (name.trim().to_owned(), Some(level))
    } else {
        (display.to_owned(), None)
    }
}

/// Post-exit signals fed to [`classify_outcome`]. Bundled into a struct so
/// the classifier stays a small-arity pure function (testable without
/// spawning `agy`).
// Independent booleans, each a distinct terminal condition the producer
// observed. Modeling them as two-variant enums or a state machine would
// obscure rather than clarify — they're orthogonal flags, not states.
#[allow(clippy::struct_excessive_bools)]
struct OutcomeSignals {
    auth_failed: bool,
    ambiguous_capture: bool,
    unresumable: bool,
    saw_terminal_answer: bool,
    saw_stdout_content: bool,
    /// Human-readable message derived from scanning this dispatch's CLI log
    /// for an `rpc error: code = …` line when no transcript terminal answer
    /// was produced. `None` when the scan was skipped (success), the file
    /// was unreadable, or no matching line was found.
    log_error: Option<String>,
}

/// True if a line reports the resume target conversation was not found
/// (`Warning: conversation "<uuid>" not found.`). Drives the producer's
/// fork-and-heal recapture path on resume for `agy` before 1.5.20 — it does
/// **not** fail the turn (`agy` produced a real answer in a fresh
/// conversation; we heal the registry locator to the new id so future turns
/// continue it).
fn is_conversation_not_found(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("conversation") && l.contains("not found")
}

/// Scan both output surfaces for the conversation-not-found signal. The
/// warning has been observed on stderr, but `agy` is loose about which
/// stream carries `Warning:` lines, so we check both (the stdout buffer
/// retains `Warning:` lines, and the stderr tail is the bounded drain).
fn conversation_not_found(stdout_lines: &[String], stderr_tail: &Mutex<VecDeque<String>>) -> bool {
    if stdout_lines.iter().any(|l| is_conversation_not_found(l)) {
        return true;
    }
    stderr_tail
        .lock()
        .is_ok_and(|buf| buf.iter().any(|l| is_conversation_not_found(l)))
}

/// The conversation id in `agy`'s refusal to resume a conversation it does not
/// have: a stream `result.error` of exactly `conversation "<uuid>" not found`
/// (agy 1.5.20 and later, probed @ 1.5.24; exit 1, no model call, no new
/// conversation). `None` for any other error.
fn refused_conversation(error: &str) -> Option<Uuid> {
    let id = error
        .trim()
        .strip_prefix("conversation \"")?
        .strip_suffix("\" not found")?;
    Uuid::parse_str(id).ok()
}

/// The failure message for a resume `agy` refused because it no longer has
/// the conversation. The agent keeps its conversation id, so every later send
/// fails the same way; the message says how to go on.
fn conversation_gone_message(agy_error: &str) -> String {
    format!(
        "Antigravity no longer has this agent's conversation ({agy_error}), so the agent \
         cannot continue it. It may have been deleted, for example with `agy conversations \
         clean`. Add a new Antigravity agent to start a new conversation."
    )
}

/// Scan a per-dispatch `agy` CLI log for the first RPC/status error line —
/// both the old `rpc error: code = …` gRPC shape and agy 1.0.4's
/// `<STATUS> (code N): …` shape — and return a human-readable message, or
/// `None` if the file is missing/unreadable or contains no matching line.
///
/// Why this exists: `agy` exits 0 with empty stdout/stderr on
/// `RESOURCE_EXHAUSTED` (quota) and similar RPC failures — the *only* place
/// the underlying cause appears is the per-invocation CLI log. Per-dispatch
/// log isolation (we pass `--log-file <our-path>`) means a positive match
/// always belongs to *this* turn, never a concurrent `agy`.
///
/// Known limitation: a deliberate display-only surface. The log line for
/// `RESOURCE_EXHAUSTED` actually includes a `Resets in 143h34m25s` suffix
/// (verified against captured logs); we carry that text through as part of
/// the displayed message but do **not** parse it into structured retry
/// metadata or schedule any auto-retry — those are explicit non-goals (see
/// the failure-message plan's "Out of scope" section).
fn scan_agy_log_for_error(path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(path).ok()?;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        let Some(idx) = find_rpc_error_marker(line) else {
            continue;
        };
        // Trim `agy`'s leading log preamble (timestamp + goroutine + file:line)
        // so the displayed message is the RPC text, not a Go log header.
        let detail = line[idx..].trim_start();
        return Some(rpc_error_to_message(detail));
    }
    None
}

/// Find the byte index where a gRPC status error begins in an `agy` log line,
/// or `None` if the line carries no recognizable RPC error.
///
/// Two `agy` formats are matched:
/// - Old gRPC plumbing: `… rpc error: code = <Code> desc = …`.
/// - agy 1.0.4: `… <STATUS> (code <NNN>): <message>` (e.g.
///   `RESOURCE_EXHAUSTED (code 429): Individual quota reached…`) — the
///   `rpc error: code = ` / `desc = ` wrapper was dropped, so anchor on the
///   ` (code <digit>` token and back up to the start of the `<STATUS>` word so
///   the surfaced detail begins at the status, not the Go log preamble.
fn find_rpc_error_marker(line: &str) -> Option<usize> {
    let lower = line.to_ascii_lowercase();
    if let Some(idx) = lower.find("rpc error: code = ") {
        return Some(idx);
    }
    let paren = lower.match_indices(" (code ").find_map(|(i, _)| {
        lower[i + " (code ".len()..]
            .starts_with(|c: char| c.is_ascii_digit())
            .then_some(i)
    })?;
    let start = line[..paren]
        .rfind(char::is_whitespace)
        .map_or(0, |s| s + 1);
    Some(start)
}

/// Map an RPC error detail line into a user-facing failure message.
///
/// Known codes get an authored prefix; the log's own descriptive tail is
/// appended verbatim because for `RESOURCE_EXHAUSTED` it carries the
/// `Resets in <duration>` info that the user wants — but as plain text
/// only, never parsed into a retry schedule. Unknown codes pass through as
/// `Antigravity error: <line>` so a never-seen-before RPC failure still
/// surfaces a meaningful root cause instead of "agy exited without
/// producing an answer".
fn rpc_error_to_message(detail: &str) -> String {
    // `agy` has been observed emitting both `ResourceExhausted` (camel-case;
    // recent CLI logs) and `RESOURCE_EXHAUSTED` (screaming-snake; older
    // captures). Normalize for matching.
    let lower = detail.to_ascii_lowercase().replace('_', "");
    if lower.contains("resourceexhausted") {
        let tail = extract_rpc_descriptive_tail(detail);
        let mut msg =
            "Antigravity quota exhausted — Google Cloud individual quota reached.".to_owned();
        if !tail.is_empty() {
            msg.push(' ');
            msg.push_str(&tail);
        }
        return msg;
    }
    // Unknown/never-observed code: run it through the same descriptive-tail
    // extraction as the quota branch — strips the `rpc error: code = … desc = `
    // plumbing or agy 1.0.4's `<STATUS> (code N): ` prefix and collapses the
    // doubled message — so the user sees the cause rather than Go boilerplate.
    format!(
        "Antigravity error: {}",
        extract_rpc_descriptive_tail(detail)
    )
}

/// Strip the `rpc error: code = <CODE> desc = ` prefix and the duplicated
/// trailing repetition `agy` logs (`"<msg>: <msg>"`), keeping only the
/// human-readable descriptive sentence. Falls back to the raw detail when
/// the shape doesn't match — the caller doesn't depend on the strip
/// succeeding, just on getting a reasonable string back.
fn extract_rpc_descriptive_tail(detail: &str) -> String {
    let after_desc = detail
        .split_once("desc = ")
        .map_or(detail, |(_, rest)| rest);
    let trimmed = after_desc.trim().trim_end_matches('.').trim();
    // `agy` logs the message doubled (`"<msg>: <msg>"`). The duplication colon
    // is the `": "` whose two period-stripped halves are equal — try every
    // boundary, because the message itself can contain a colon (agy 1.0.4's
    // `RESOURCE_EXHAUSTED (code 429): …` shape has one, so splitting on the
    // first `": "` would cut in the wrong place).
    let halved = trimmed
        .match_indices(": ")
        .find_map(|(i, _)| {
            let first = trimmed[..i].trim_end_matches('.').trim();
            let second = trimmed[i + 2..].trim_end_matches('.').trim();
            (first == second).then_some(second)
        })
        .unwrap_or(trimmed);
    // agy 1.0.4 prefixes the human message with `<STATUS> (code <N>): `; strip
    // it so the surfaced tail is just the message (the old `desc = ` form had
    // no such prefix).
    halved
        .split_once("): ")
        .filter(|(prefix, _)| prefix.contains("(code "))
        .map_or(halved, |(_, rest)| rest)
        .to_owned()
}

/// Build the terminal `TurnOutcome` from the post-exit signals. Pure so the
/// classification logic is unit-tested without spawning `agy`.
///
/// Precedence: auth fast-fail → ambiguous capture →
/// stdout `Error:` line → log-derived RPC error → unresumable-with-a-streamed-reply
/// (required recapture failed) → **transcript terminal answer → Completed** →
/// output-but-no-answer (adapter failure) → no output (adapter failure). A
/// concrete stdout `Error:` line wins over a log-derived RPC error (more direct
/// signal); the log-derived RPC error wins over the diagnostic
/// "transcript-path-may-have-changed" branch (the RPC error is the real root
/// cause). `agy` exits 0 universally, so neither the exit code nor a transcript
/// `status` drives this.
///
/// **Completed requires a transcript-derived terminal answer** (`saw_terminal_answer`).
/// stdout is no longer the displayed answer — `agy` replays the whole
/// conversation to stdout on resume, so we render only the transcript's
/// per-turn `PLANNER_RESPONSE` record (see [`record_to_live_events`]). That
/// makes `saw_stdout_content` mean only "agy produced *some* output," not "the
/// user saw an answer." So if `agy` produced output but no terminal answer
/// could be read from the transcript (e.g. the brittle `.system_generated/`
/// path changed, or the answer record never landed), we fail **loud** with an
/// actionable message rather than silently completing a blank turn — consistent
/// with the adapter's fail-loud posture elsewhere (unresumable, ambiguous,
/// fork-can't-heal). The producer gives the post-exit drain a bounded retry
/// first, so this can't misfire on a normal flush lag.
///
/// Stale-resume (conversation-not-found) on `agy` before 1.5.20 is
/// intentionally **not** a failure here — the producer heals it (recaptures
/// the forked conversation, whose transcript carries the terminal answer) and
/// the turn completes. 1.5.20 and later refuse the resume, and that stream
/// failure gets an authored message saying how to go on.
///
/// `stream_result` is the terminal `result` event when `agy` emitted one. It
/// is the most direct statement of what happened, so a failure there wins over
/// the older text-scraped signals — but a *success* there only corroborates:
/// `Completed` still requires a terminal answer in the transcript, because the
/// transcript is what the UI renders and agy 1.1.18's own changelog records a
/// dropped stream once reporting a failed turn as a clean success.
///
/// `stderr_auth` / `stderr_error` are the signals [`StderrSignals`] recorded as
/// stderr was drained; they are passed in rather than re-derived from
/// `stderr_tail` because that tail evicts. The tail itself is used only for the
/// human-readable fallback message when nothing above matched.
fn classify_outcome(
    sig: &OutcomeSignals,
    stdout_lines: &[String],
    stream_result: Option<&stream::StreamResult>,
    stderr_auth: bool,
    stderr_error: Option<String>,
    stderr_tail: &Mutex<VecDeque<String>>,
) -> TurnOutcome {
    if sig.auth_failed {
        return TurnOutcome::Failed {
            kind: FailureKind::AuthFailure,
            message: ANTIGRAVITY_AUTH_MESSAGE.to_owned(),
        };
    }
    if sig.ambiguous_capture {
        return TurnOutcome::Failed {
            kind: FailureKind::AdapterFailure,
            message: "could not unambiguously identify this Antigravity conversation (concurrent same-directory dispatch) — retry".to_owned(),
        };
    }
    // Note: persisting the captured locator is now the dispatcher sink's job;
    // a persist failure fails the turn there, not here. The adapter only
    // classifies what it observed about the `agy` run itself.
    //
    // **The single auth surface in this function.** Every auth-flavored line,
    // on either stream, resolves here — the line need not be `Error:`-prefixed
    // (`Authentication required…` is not), so it is checked before, and
    // separately from, the error scan below.
    //
    // The producer normally fast-fails mid-run and sets `sig.auth_failed`
    // above; this covers `agy` exiting before that was observed. In practice
    // the stdout half is unreachable — the producer's stdout arm matches the
    // same predicate synchronously per line and breaks *before* the
    // `Error:`/`Warning:` filter that populates `stdout_lines`, so an auth line
    // can never reach this slice. It is scanned anyway so this pure function's
    // contract is self-contained ("an auth line in either input is an auth
    // failure") instead of silently depending on a filter ordering maintained
    // in the producer's `select!` loop, which a later edit there could change
    // without anything here noticing.
    if stderr_auth || stdout_lines.iter().any(|line| is_auth_failure_line(line)) {
        return TurnOutcome::Failed {
            kind: FailureKind::AuthFailure,
            message: ANTIGRAVITY_AUTH_MESSAGE.to_owned(),
        };
    }
    // The stream's own terminal verdict, when it failed. This is the most
    // direct statement available of why the turn ended, so it outranks the
    // text-scraped `Error:` lines below — those are the pre-stream signals and
    // now serve older `agy` builds and runs that died before emitting
    // `result`. Auth-shaped text still routes to the authored auth message,
    // keeping the "one auth surface" property above intact.
    //
    // Only a *failure* is consumed here. A `SUCCESS` result deliberately falls
    // through to the transcript-terminal-answer requirement below: the
    // transcript is what the UI renders, and agy 1.1.18 shipped a fix for a
    // dropped stream reporting a failed turn as a clean success — so a stream
    // that says "fine" is corroboration, never a substitute.
    //
    // **Gated on the turn having produced no answer.** Live-probed @ 1.1.19:
    // `agy` tainted the whole turn's `result.status` with `ERROR` when a single
    // tool call was rejected, even though the model recovered and answered —
    // e.g. a `view_file` on a missing path yielded
    // `status:"ERROR"` + `… invalid tool call error (invalid_args) failed to
    // read file …` on a turn whose transcript carried a normal answer. agy
    // 1.4.2 no longer does this (the same turn ends `status:"SUCCESS"`); the
    // gate stays for builds that still do. Failing on that would mark every
    // recovered tool failure as a failed turn, which is ordinary agentic
    // behavior, and the failure is already surfaced precisely — as a failed
    // *tool* row, from the transcript or the stream. So a terminal
    // answer wins: same shape as the streamed-then-error rescue recorded as
    // G17 in `harness-behavior.md` (observed on a since-removed harness),
    // and it leaves the no-answer cases (timeout, hard failure) failing as
    // they should. Residual risk mirrors G17's: a turn that genuinely failed
    // *after* answering renders as success. A print timeout is the one such
    // failure `agy` names, so it is failed first.
    if let Some(result) = stream_result
        && result.print_timeout
    {
        return TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message: result.error.clone().unwrap_or_else(|| {
                format!(
                    "Antigravity ended the turn at its {PRINT_TIMEOUT} limit; the reply may \
                     be incomplete"
                )
            }),
        };
    }
    if let Some(result) = stream_result
        && !result.succeeded
        && !sig.saw_terminal_answer
        && let Some(error) = result.error.as_deref()
    {
        let (kind, message) = if is_auth_failure_line(error) {
            (
                FailureKind::AuthFailure,
                ANTIGRAVITY_AUTH_MESSAGE.to_owned(),
            )
        } else if refused_conversation(error).is_some() {
            (FailureKind::HarnessError, conversation_gone_message(error))
        } else {
            (FailureKind::HarnessError, error.to_owned())
        };
        return TurnOutcome::Failed { kind, message };
    }
    // A concrete `Error:` line is the real root cause and must win over the
    // generic "unresumable" classification below — e.g. a first turn that
    // timed out and so never created a conversation dir should surface the
    // timeout, not "conversation could not be located."
    //
    // **Both streams are considered.** `agy` 1.1.x moved its `Error:` lines
    // from stdout to stderr (probed @ 1.1.19: the print-timeout error is now
    // `Error: timeout waiting for response` on stderr with exit 1, where it
    // used to be `Error: timed out waiting for response` on stdout with exit
    // 0). stdout wins to preserve the previous precedence and keep older `agy`
    // builds working; the stderr line — captured as it was drained, not
    // rescanned from the evicting tail — restores the real `HarnessError`
    // message on current ones. Without it a timeout degrades to the generic
    // "exited without producing an answer" `AdapterFailure` below.
    //
    // **Deliberately not gated on `saw_terminal_answer`, unlike the stream
    // branch above.** That gate exists because agy taints a whole turn's
    // `result.status` when one tool call is rejected. This branch is left
    // ungated because the text channel is not known to carry that failure mode
    // at all: before the stream was adopted, this exact scenario — tool
    // rejected, model recovers and answers — classified as `Completed` through
    // this very code, with the only symptom a stuck tool row. That is only
    // possible if neither scan found anything, which is observation, not
    // inference. It is **not** a claim that a text `Error:` line and a stream
    // `result.ERROR` mean the same thing in general; if a rejected tool ever
    // does print here, this branch needs the same gate.
    //
    // No auth re-check here: the branch above already returned for any
    // auth-flavored line, on either stream, so anything reaching this point is
    // a genuine harness error. (An `is_auth_failure_line` test used to sit
    // here; it was unreachable even before stderr was consulted, because
    // `stdout_lines` cannot contain an auth line — see above.)
    if let Some(error) = first_error_line(stdout_lines).or(stderr_error) {
        return TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message: error,
        };
    }
    // Log-derived RPC error: the only place `RESOURCE_EXHAUSTED` / network
    // failures surface (stdout/stderr stay empty and `agy` exits 0). Wins
    // over the diagnostic "transcript-path-may-have-changed" branches below
    // because it names the real root cause; loses to a stdout `Error:` line
    // above because that's a more direct user-visible signal.
    if let Some(log_message) = sig.log_error.as_deref() {
        return TurnOutcome::Failed {
            kind: FailureKind::HarnessError,
            message: log_message.to_owned(),
        };
    }
    // Unresumable only matters when a reply actually streamed: a required
    // (re)capture couldn't locate the conversation, so completing on that
    // stdout answer would leave an agent that loses context every turn. Fail
    // loud. (When no reply streamed, fall through to the "no answer" case —
    // claiming "produced a reply" would be inaccurate.)
    if sig.unresumable && sig.saw_stdout_content {
        return TurnOutcome::Failed {
            kind: FailureKind::AdapterFailure,
            message: "Antigravity produced a reply but its conversation could not be located, so the agent cannot be resumed — retry; if it persists, the adapter's transcript path may need updating".to_owned(),
        };
    }
    if sig.saw_terminal_answer {
        return TurnOutcome::Completed;
    }
    // Output appeared on stdout but no terminal answer was readable from the
    // transcript. Since stdout is no longer rendered, completing here would
    // show the user a blank "successful" turn — fail loud instead so the cause
    // (likely a `.system_generated/` transcript-path change) is visible.
    if sig.saw_stdout_content {
        return TurnOutcome::Failed {
            kind: FailureKind::AdapterFailure,
            message: "Antigravity produced output but Switchboard could not read the answer from the conversation transcript — the .system_generated/ transcript path may have changed (see docs/research/archive/antigravity-cli-observed.md); retry".to_owned(),
        };
    }
    let tail = crate::subprocess::format_stderr_tail(stderr_tail);
    let message = if tail.is_empty() {
        "agy exited without producing an answer".to_owned()
    } else {
        format!("agy exited without producing an answer; stderr: {tail}")
    };
    TurnOutcome::Failed {
        kind: FailureKind::AdapterFailure,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// How long a stopped turn may take to end: the two-second grace for a
    /// process that ignores SIGTERM, and a wide margin for a loaded machine.
    #[cfg(unix)]
    const STOP_ENDS_SOON: Duration = Duration::from_secs(7);

    /// A turn whose `agy` is `sh -c script`, spawned as the adapter spawns
    /// `agy` (its own process group, both outputs piped), with the producer
    /// held at `test_gates`.
    #[cfg(unix)]
    struct GatedTurn {
        producer: tokio::task::JoinHandle<()>,
        events: tokio::sync::mpsc::UnboundedReceiver<AdapterEvent>,
        cancel: CancellationToken,
    }

    #[cfg(unix)]
    impl GatedTurn {
        /// `pid_file` is the script's `$0`, for it to write its leftover's
        /// pid to; `home` is the turn's home directory.
        fn start(script: &str, home: &Path, pid_file: &Path, test_gates: TestGates) -> Self {
            let mut child = tokio::process::Command::new("sh")
                .arg("-c")
                .arg(script)
                .arg(pid_file)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .process_group(0)
                .spawn()
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            let stderr = child.stderr.take().unwrap();
            let (tx, events) = tokio::sync::mpsc::unbounded_channel();
            let cancel = CancellationToken::new();
            let turn_id = Uuid::now_v7();
            let producer = tokio::spawn(run_producer(ProducerCtx {
                child,
                stdout,
                stderr,
                tx,
                turn_id,
                agent_id: Uuid::now_v7(),
                home_dir: home.to_owned(),
                resume_id: None,
                harness_version: String::new(),
                mcp_servers: Vec::new(),
                skills: Vec::new(),
                prompt: "hi".to_owned(),
                log_file_path: build_log_file_path(turn_id),
                cancel_token: cancel.clone(),
                test_gates,
            }));
            Self {
                producer,
                events,
                cancel,
            }
        }

        /// Wait for the producer to reach `gate`, Stop the turn while it is
        /// held there, then let it go on. Returns the turn's events and how
        /// long it took from the Stop to end.
        async fn stop_at(mut self, gate: &TestGate) -> (Vec<AdapterEvent>, Duration) {
            tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
                .await
                .expect("the turn reaches the gate");
            let stopped = std::time::Instant::now();
            self.cancel.cancel();
            gate.release.notify_one();
            tokio::time::timeout(Duration::from_secs(10), self.producer)
                .await
                .expect("the Stop ends the turn")
                .unwrap();
            let took = stopped.elapsed();
            let mut events = Vec::new();
            while let Ok(event) = self.events.try_recv() {
                events.push(event);
            }
            (events, took)
        }
    }

    /// Whether the process whose pid is in `pid_file` is gone within a few
    /// seconds, killing it if not: once killed, it lingers until the system
    /// reaps it.
    #[cfg(unix)]
    async fn ends_soon(pid_file: &Path) -> bool {
        let pid = nix::unistd::Pid::from_raw(
            std::fs::read_to_string(pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap(),
        );
        for _ in 0..300 {
            if nix::sys::signal::kill(pid, None).is_err() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL);
        false
    }

    #[cfg(unix)]
    fn has_turn_end(events: &[AdapterEvent]) -> bool {
        events
            .iter()
            .any(|e| matches!(e, AdapterEvent::TurnEnd { .. }))
    }

    /// `agy` exits leaving a `sleep` in its process group that holds both its
    /// outputs, and a Stop arrives once the exit is confirmed: `agy` has been
    /// reaped, so the adapter no longer knows its pid. The Stop ends the turn
    /// with no terminal and kills the `sleep` through the group id saved at
    /// spawn.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_held_at_agys_confirmed_exit_kills_the_child_holding_its_outputs() {
        let home = TempDir::new().unwrap();
        let pid_file = home.path().join("leftover.pid");
        let gate = Arc::new(TestGate::default());
        let turn = GatedTurn::start(
            r#"sleep 10 & echo $! > "$0"; exit 0"#,
            home.path(),
            &pid_file,
            TestGates {
                exit_confirmed: Some(Arc::clone(&gate)),
                ..TestGates::default()
            },
        );

        let (events, took) = turn.stop_at(&gate).await;
        let ended = ends_soon(&pid_file).await;
        assert!(
            !has_turn_end(&events),
            "a stopped turn ends with no terminal: {events:?}"
        );
        assert!(ended, "the Stop killed the child agy left behind");
        assert!(took < STOP_ENDS_SOON, "took {took:?}");
    }

    /// The Stop's SIGTERM is not the end of it: a leftover that ignores
    /// SIGTERM is killed once the grace for the group to empty runs out.
    /// `agy` exits only after the leftover has set SIGTERM aside and written
    /// its pid, so the leftover is ready by the time the exit is confirmed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_held_at_agys_confirmed_exit_kills_a_child_that_ignores_sigterm() {
        let home = TempDir::new().unwrap();
        let pid_file = home.path().join("leftover.pid");
        let gate = Arc::new(TestGate::default());
        let turn = GatedTurn::start(
            r#"sh -c 'trap "" TERM; echo $$ > "$0.tmp" && mv "$0.tmp" "$0"; exec sleep 10' "$0" &
while [ ! -e "$0" ]; do sleep 0.01; done; exit 0"#,
            home.path(),
            &pid_file,
            TestGates {
                exit_confirmed: Some(Arc::clone(&gate)),
                ..TestGates::default()
            },
        );

        let (events, took) = turn.stop_at(&gate).await;
        let ended = ends_soon(&pid_file).await;
        assert!(
            !has_turn_end(&events),
            "a stopped turn ends with no terminal: {events:?}"
        );
        assert!(ended, "the Stop killed the child that ignored SIGTERM");
        assert!(
            took >= crate::subprocess::TERMINATE_GRACE,
            "the child outlived the SIGTERM, so the grace ran out: took {took:?}"
        );
        assert!(took < STOP_ENDS_SOON, "took {took:?}");
    }

    /// `agy` exits with stdout closed, leaving a `sleep` in its process group
    /// that holds stderr, and a Stop arrives while the turn waits for stderr
    /// after its read loop has ended: the Stop ends the turn with no terminal
    /// and kills the `sleep` through the group id saved at spawn.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_while_waiting_for_stderr_after_agy_exits_kills_what_holds_it() {
        let home = TempDir::new().unwrap();
        let pid_file = home.path().join("leftover.pid");
        let gate = Arc::new(TestGate::default());
        let turn = GatedTurn::start(
            r#"exec 1>&-; sleep 10 >/dev/null & echo $! > "$0"; exit 0"#,
            home.path(),
            &pid_file,
            TestGates {
                stderr_wait: Some(Arc::clone(&gate)),
                ..TestGates::default()
            },
        );

        let (events, took) = turn.stop_at(&gate).await;
        let ended = ends_soon(&pid_file).await;
        assert!(
            !has_turn_end(&events),
            "a stopped turn ends with no terminal: {events:?}"
        );
        assert!(ended, "the Stop killed the process holding stderr");
        assert!(took < STOP_ENDS_SOON, "took {took:?}");
    }

    /// Lines reach stderr while the runtime is held past the post-exit limit,
    /// as on a starved machine, so the drain task, waiting on an empty pipe,
    /// never gets to read them before it is stopped; a `sleep` holds the pipe
    /// open. The lines still reach the signals and the tail.
    #[cfg(unix)]
    #[tokio::test]
    async fn finishing_stderr_takes_the_lines_its_drain_never_got_to_read() {
        let dir = TempDir::new().unwrap();
        let (go, written) = (dir.path().join("go"), dir.path().join("written"));
        let mut agy = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(
                r#"while [ ! -e "$0" ]; do sleep 0.01; done
printf 'Warning: conversation "x" not found.\nError: boom\n' >&2; : > "$1"; exec sleep 10"#,
            )
            .arg(&go)
            .arg(&written)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let signals = Arc::new(StderrSignals::default());
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let stderr = Arc::new(AgyStderr::new(
            agy.stderr.take().unwrap(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Arc::clone(&tail),
            "antigravity",
            {
                let signals = Arc::clone(&signals);
                move |line| signals.observe(line)
            },
        ));
        let mut task = Some(tokio::spawn({
            let stderr = Arc::clone(&stderr);
            async move { stderr.run().await }
        }));
        // The drain starts on the empty pipe, and the runtime's clock passes
        // the limit, so finishing will not wait.
        let limit = tokio::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(50)).await;
        std::fs::write(&go, "").unwrap();
        for _ in 0..2000 {
            if written.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(written.exists(), "the lines were written");

        finish_stderr(&mut task, &stderr, limit, Uuid::now_v7(), Uuid::now_v7()).await;
        assert_eq!(
            tail.lock().unwrap().iter().collect::<Vec<_>>(),
            ["Warning: conversation \"x\" not found.", "Error: boom"]
        );
        assert_eq!(signals.first_error().as_deref(), Some("Error: boom"));
    }

    struct DrainTestState {
        cursor: usize,
        turn_id: TurnId,
        parser_state: AntigravityParserState,
        saw_terminal_answer: bool,
        model: Option<(String, Option<String>)>,
        tx: tokio::sync::mpsc::UnboundedSender<AdapterEvent>,
        rx: tokio::sync::mpsc::UnboundedReceiver<AdapterEvent>,
    }

    impl DrainTestState {
        fn new() -> Self {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            Self {
                cursor: 0,
                turn_id: Uuid::now_v7(),
                parser_state: AntigravityParserState::default(),
                saw_terminal_answer: false,
                model: None,
                tx,
                rx,
            }
        }

        fn drain(&mut self, path: &Path) {
            drain_transcript(
                path,
                &mut self.cursor,
                self.turn_id,
                &mut self.parser_state,
                &mut self.saw_terminal_answer,
                &mut self.model,
                &self.tx,
            );
        }

        fn take_events(&mut self) -> Vec<AdapterEvent> {
            let mut events = Vec::new();
            while let Ok(event) = self.rx.try_recv() {
                events.push(event);
            }
            events
        }
    }

    fn handoff_transcript_records() -> [String; 5] {
        [
            serde_json::json!({
                "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
                "tool_calls": [{"name": "run_command", "args": {"CommandLine": "\"pwd\""}}]
            })
            .to_string(),
            serde_json::json!({
                "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
                "tool_calls": [{"name": "run_command", "args": {"CommandLine": "pwd"}}]
            })
            .to_string(),
            serde_json::json!({
                "step_index": 2, "source": "MODEL", "type": "RUN_COMMAND", "status": "DONE",
                "content": "ok"
            })
            .to_string(),
            serde_json::json!({
                "step_index": 3, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
                "thinking": "checking"
            })
            .to_string(),
            serde_json::json!({
                "step_index": 4, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
                "content": "done"
            })
            .to_string(),
        ]
    }

    #[test]
    fn probe_binary_returns_binary_not_found_for_nonexistent_name() {
        let result = probe_binary_by_name(
            "switchboard-antigravity-probe-binary-that-definitely-does-not-exist",
        );
        assert!(matches!(result, Err(DispatchError::BinaryNotFound)));
    }

    #[test]
    fn seed_carry_forward_model_returns_last_prefix_announcement() {
        // The resume seed for the live carry-forward: an announcement on turn 1,
        // an unchanged turn 2 → seed returns the carried (tier-stripped) value.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("transcript.jsonl");
        let content = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\none\n</USER_REQUEST>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini 3.1 Pro (High).</USER_SETTINGS_CHANGE>"}"#,
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-05-19T19:00:01Z","content":"a"}"#,
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:01:00Z","content":"<USER_REQUEST>\ntwo\n</USER_REQUEST>"}"#,
            "",
        ]
        .join("\n");
        std::fs::write(&path, &content).unwrap();
        let cursor = paths::complete_line_count(&path);
        assert_eq!(
            seed_carry_forward_model(&path, cursor),
            Some(("Gemini 3.1 Pro".to_owned(), Some("high".to_owned())))
        );
    }

    #[test]
    fn seed_carry_forward_model_is_none_without_announcement() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("transcript.jsonl");
        let content = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-05-19T19:00:00Z","content":"<USER_REQUEST>\nhi\n</USER_REQUEST>"}"#,
            "\n",
        );
        std::fs::write(&path, content).unwrap();
        let cursor = paths::complete_line_count(&path);
        assert_eq!(seed_carry_forward_model(&path, cursor), None);
    }

    #[test]
    fn build_args_disables_slash_commands_so_a_slash_message_reaches_the_model() {
        // agy print mode answers its own slash commands locally: `/model`
        // prints a TSV row and creates no conversation, `/clear` exits 2.
        // Switchboard sends always target the model, so the flag is
        // unconditional — not gated on the prompt's first character.
        let log = PathBuf::from("/tmp/x.log");
        for prompt in ["/model", "/clear", "plain message"] {
            let args = build_args(&bare_agent(), prompt, Path::new("/work/proj"), None, &log);
            assert!(
                args.contains(&"--disable-slash-commands".to_owned()),
                "{args:?}"
            );
            assert_eq!(args[1], prompt, "slash text is passed through verbatim");
        }
    }

    #[test]
    fn build_args_space_prefixes_dash_leading_prompts() {
        // agy 1.1.18 rejects a prompt whose value is exactly a flag token
        // (exit 2, pre-dispatch). The guard covers every dash-leading prompt,
        // not just real flag names, to avoid mirroring agy's flag list.
        let log = PathBuf::from("/tmp/x.log");
        for (prompt, transported) in [
            ("--sandbox", " --sandbox"),
            ("-p", " -p"),
            ("--notaflag", " --notaflag"),
            ("- a markdown bullet", " - a markdown bullet"),
        ] {
            let args = build_args(&bare_agent(), prompt, Path::new("/work/proj"), None, &log);
            assert_eq!(args[1], transported, "{args:?}");
        }
    }

    #[test]
    fn build_args_leaves_non_dash_prompts_untouched() {
        let log = PathBuf::from("/tmp/x.log");
        for prompt in ["hello", "/model", " already spaced", ""] {
            let args = build_args(&bare_agent(), prompt, Path::new("/work/proj"), None, &log);
            assert_eq!(args[1], prompt, "{args:?}");
        }
    }

    #[test]
    fn build_args_first_turn_omits_conversation() {
        let log = PathBuf::from("/tmp/x.log");
        let args = build_args(&bare_agent(), "hello", Path::new("/work/proj"), None, &log);
        assert_eq!(args[0], "-p");
        assert_eq!(args[1], "hello");
        assert!(!args.contains(&"--conversation".to_owned()));
        assert!(args.contains(&"--dangerously-skip-permissions".to_owned()));
        let idx = args.iter().position(|a| a == "--log-file").unwrap();
        assert_eq!(args[idx + 1], "/tmp/x.log");
    }

    #[test]
    fn build_args_passes_generous_print_timeout() {
        // agy's --print-timeout defaults to 5m and is a whole-turn wall-clock
        // cap; we override it so long turns aren't cut while actively working.
        let log = PathBuf::from("/tmp/x.log");
        for resume in [None, Some(Uuid::new_v4())] {
            let args = build_args(
                &bare_agent(),
                "hello",
                Path::new("/work/proj"),
                resume,
                &log,
            );
            let idx = args
                .iter()
                .position(|a| a == "--print-timeout")
                .expect("must pass --print-timeout");
            assert_eq!(args[idx + 1], "24h");
        }
    }

    #[test]
    fn build_args_establishes_the_workspace_via_add_dir() {
        // `--add-dir <cwd>` is load-bearing: without it `agy` runs the model's
        // file/command tools against $HOME, not the project dir.
        let log = PathBuf::from("/tmp/x.log");
        let args = build_args(&bare_agent(), "hello", Path::new("/work/proj"), None, &log);
        let idx = args
            .iter()
            .position(|a| a == "--add-dir")
            .expect("must pass --add-dir");
        assert_eq!(args[idx + 1], "/work/proj");
    }

    #[test]
    fn build_args_resume_passes_conversation_uuid() {
        let uuid = Uuid::new_v4();
        let log = PathBuf::from("/tmp/y.log");
        let args = build_args(
            &bare_agent(),
            "hi",
            Path::new("/work/proj"),
            Some(uuid),
            &log,
        );
        let idx = args.iter().position(|a| a == "--conversation").unwrap();
        assert_eq!(args[idx + 1], uuid.to_string());
        // Workspace is re-established on resume too (agy is one-shot).
        assert!(args.contains(&"--add-dir".to_owned()));
    }

    #[test]
    fn build_args_sends_the_selected_model_and_effort_every_dispatch() {
        // Sent on resumes too, not just first turns: probe-confirmed that
        // `--model` overrides a conversation's prior model mid-session while
        // keeping its context, so one uniform path beats a change-only case.
        let log = PathBuf::from("/tmp/x.log");
        let agent = AgentRecord {
            model: Some("gemini-3.1-pro".to_owned()),
            effort: Some("high".to_owned()),
            ..bare_agent()
        };
        for resume in [None, Some(Uuid::now_v7())] {
            let args = build_args(&agent, "hi", Path::new("/work/proj"), resume, &log);
            let model_at = args.iter().position(|a| a == "--model").expect("--model");
            assert_eq!(args[model_at + 1], "gemini-3.1-pro");
            let effort_at = args.iter().position(|a| a == "--effort").expect("--effort");
            assert_eq!(args[effort_at + 1], "high");
        }
    }

    #[test]
    fn build_args_omits_both_flags_when_nothing_is_selected() {
        let log = PathBuf::from("/tmp/x.log");
        let args = build_args(&bare_agent(), "hi", Path::new("/work/proj"), None, &log);
        assert!(!args.iter().any(|a| a == "--model"), "{args:?}");
        assert!(!args.iter().any(|a| a == "--effort"), "{args:?}");
    }

    #[test]
    fn build_args_sends_a_no_axis_model_without_an_effort() {
        // `agy` lists the orchestrator models with no effort level.
        let log = PathBuf::from("/tmp/x.log");
        let agent = AgentRecord {
            model: Some("gemini-pro-orchestrator-neon".to_owned()),
            effort: None,
            ..bare_agent()
        };
        let args = build_args(&agent, "hi", Path::new("/work/proj"), None, &log);
        assert!(args.iter().any(|a| a == "--model"), "{args:?}");
        assert!(!args.iter().any(|a| a == "--effort"), "{args:?}");
    }

    #[test]
    fn build_args_never_sends_an_effort_without_a_model() {
        // Structural backstop. The persistence boundary already refuses to
        // store this (`CoreError::EffortWithoutModel`); this guarantees that
        // even a record arriving some other way cannot produce an invocation
        // `agy` would reject, since effort validity is a property of the model.
        let log = PathBuf::from("/tmp/x.log");
        let agent = AgentRecord {
            model: None,
            effort: Some("high".to_owned()),
            ..bare_agent()
        };
        let args = build_args(&agent, "hi", Path::new("/work/proj"), None, &log);
        assert!(!args.iter().any(|a| a == "--effort"), "{args:?}");
        assert!(!args.iter().any(|a| a == "--model"), "{args:?}");
    }

    #[test]
    fn build_log_file_path_is_unique_per_turn() {
        let a = build_log_file_path(Uuid::new_v4());
        let b = build_log_file_path(Uuid::new_v4());
        assert_ne!(a, b, "different turn ids must yield different log paths");
        assert!(
            a.starts_with(std::env::temp_dir()),
            "log path lives under temp dir"
        );
    }

    #[tokio::test]
    async fn dispatch_rejects_empty_prompt_before_spawn() {
        let adapter = AntigravityAdapter::with_binary_path("/nonexistent");
        let agent = AgentRecord {
            model: None,
            effort: None,
            model_choices: Vec::new(),
            effort_choices: Vec::new(),
            forked_from_session: None,
            id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            name: "a".to_owned(),
            harness: switchboard_core::HarnessKind::Antigravity,
            session_locator: None,
            created_at: Utc::now(),
        };
        let cwd = TempDir::new().unwrap();
        let result = adapter
            .dispatch(
                &agent,
                cwd.path(),
                "   ",
                Uuid::new_v4(),
                DispatchOptions::default(),
            )
            .await;
        assert!(matches!(result, Err(DispatchError::InvalidPrompt(_))));
    }

    /// Stage a `brain/<uuid>/.system_generated/logs/transcript.jsonl` whose
    /// first record is a `USER_INPUT` echoing `prompt`.
    fn stage_conversation(home: &Path, uuid: Uuid, prompt: &str) {
        let path = paths::transcript_path(home, uuid);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let record = format!(
            r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\n{prompt}\n</USER_REQUEST>"}}"#
        );
        std::fs::write(&path, format!("{record}\n")).unwrap();
    }

    #[test]
    fn correlate_binds_the_conversation_echoing_this_prompt() {
        let home = TempDir::new().unwrap();
        let since = SystemTime::now() - Duration::from_secs(1);
        let mine = Uuid::new_v4();
        let sibling = Uuid::new_v4();
        // A concurrent same-cwd dispatch's conversation, with a different
        // prompt — must NOT be bound.
        stage_conversation(home.path(), sibling, "some other agent's prompt");
        stage_conversation(home.path(), mine, "remember the word mango");

        match correlate_conversation_dir(home.path(), since, "remember the word mango") {
            CaptureOutcome::Bound(uuid) => assert_eq!(uuid, mine),
            other => panic!("expected Bound(mine), got {other:?}"),
        }
    }

    #[test]
    fn correlate_not_yet_when_no_transcript_matches() {
        let home = TempDir::new().unwrap();
        let since = SystemTime::now() - Duration::from_secs(1);
        // Brain root exists but no conversation echoes our prompt yet.
        std::fs::create_dir_all(paths::brain_root(home.path())).unwrap();
        stage_conversation(home.path(), Uuid::new_v4(), "a different prompt");
        assert!(matches!(
            correlate_conversation_dir(home.path(), since, "our prompt"),
            CaptureOutcome::NotYet
        ));
    }

    #[test]
    fn correlate_ambiguous_when_two_conversations_echo_the_same_prompt() {
        let home = TempDir::new().unwrap();
        let since = SystemTime::now() - Duration::from_secs(1);
        // Identical concurrent prompts in the same cwd — unbindable, fail loud.
        stage_conversation(home.path(), Uuid::new_v4(), "identical prompt");
        stage_conversation(home.path(), Uuid::new_v4(), "identical prompt");
        assert!(matches!(
            correlate_conversation_dir(home.path(), since, "identical prompt"),
            CaptureOutcome::Ambiguous
        ));
    }

    #[test]
    fn correlate_exact_match_does_not_bind_on_prompt_substring() {
        // A concurrent dispatch whose prompt is a *superset* of ours must not
        // be mis-bound: "summarize" must not match a transcript echoing
        // "summarize the file". Exact-match on the <USER_REQUEST> body, not
        // substring, is what closes this hole.
        let home = TempDir::new().unwrap();
        let since = SystemTime::now() - Duration::from_secs(1);
        stage_conversation(home.path(), Uuid::new_v4(), "summarize the file");
        assert!(matches!(
            correlate_conversation_dir(home.path(), since, "summarize"),
            CaptureOutcome::NotYet
        ));
    }

    /// Write a realistic `agy` CLI log naming the conversation it created.
    fn write_log(path: &Path, uuid: Uuid) {
        std::fs::write(
            path,
            format!(
                "I0529 server.go:734] Conversation using project ID: proj\n\
                 I0529 server.go:755] Created conversation {uuid}\n\
                 I0529 printmode.go:130] Print mode: conversation={uuid}, sending message\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn conversation_id_read_from_log_is_the_logged_uuid() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("agy.log");
        let uuid = Uuid::new_v4();
        write_log(&log, uuid);
        assert_eq!(conversation_id_from_log(&log), Some(uuid));
    }

    #[test]
    fn conversation_id_from_log_ignores_the_empty_starting_line() {
        // The first-turn "starting" line carries `conversationID=""` (note the
        // `ID=`, not `conversation=`) — it must not be mistaken for an id.
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("agy.log");
        let uuid = Uuid::new_v4();
        std::fs::write(
            &log,
            format!(
                "I0529 printmode.go:71] Print mode: starting (promptLength=22, conversationID=\"\")\n\
                 I0529 server.go:755] Created conversation {uuid}\n"
            ),
        )
        .unwrap();
        assert_eq!(conversation_id_from_log(&log), Some(uuid));
    }

    #[test]
    fn conversation_id_from_log_returns_last_so_a_fork_wins() {
        // A fork logs the stale resume id, then mints + logs a fresh one; the
        // fresh (last) id must win so we heal to the conversation that actually
        // carries this turn's answer.
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("agy.log");
        let stale = Uuid::new_v4();
        let fresh = Uuid::new_v4();
        std::fs::write(
            &log,
            format!(
                "I0529 printmode.go:130] Print mode: conversation={stale}, sending message\n\
                 I0529 server.go] Warning: conversation \"{stale}\" not found.\n\
                 I0529 server.go:755] Created conversation {fresh}\n\
                 I0529 printmode.go:130] Print mode: conversation={fresh}, sending message\n"
            ),
        )
        .unwrap();
        assert_eq!(conversation_id_from_log(&log), Some(fresh));
    }

    #[test]
    fn conversation_id_from_log_ignores_a_half_written_final_line() {
        // The producer reads the log *while* `agy` is writing it (every poll
        // tick). A partially-flushed final id line yields fewer than 36 chars,
        // so `uuid_prefix` fails to parse and we return None and keep polling —
        // never binding a truncated-but-wrong id. Pins the "safe to read
        // mid-write" property the polling design relies on.
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("agy.log");
        // No trailing newline; the uuid is cut short mid-flush.
        std::fs::write(
            &log,
            "I0529 server.go:755] Created conversation 7b1024a8-f1df-",
        )
        .unwrap();
        assert_eq!(conversation_id_from_log(&log), None);
    }

    #[test]
    fn conversation_id_from_log_none_when_absent_or_unreadable() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("agy.log");
        std::fs::write(&log, "I0529 server.go] nothing relevant here\n").unwrap();
        assert_eq!(conversation_id_from_log(&log), None);
        // Missing file → None (not an error).
        assert_eq!(
            conversation_id_from_log(&dir.path().join("missing.log")),
            None
        );
    }

    #[test]
    fn capture_prefers_the_log_and_is_immune_to_a_same_prompt_sibling() {
        // The log names *our* conversation directly. Even with a sibling
        // conversation echoing the identical prompt on disk (which would make
        // the brain-dir fallback `Ambiguous`), capture binds our logged id with
        // no ambiguity — the concurrency-safety the log path buys.
        let dir = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let log = dir.path().join("agy.log");
        let mine = Uuid::new_v4();
        write_log(&log, mine);
        let since = SystemTime::now() - Duration::from_secs(1);
        stage_conversation(home.path(), Uuid::new_v4(), "identical prompt");
        stage_conversation(home.path(), mine, "identical prompt");
        match capture_conversation_id(&log, home.path(), since, "identical prompt") {
            CaptureOutcome::Bound(uuid) => assert_eq!(uuid, mine),
            other => panic!("expected Bound(mine) from the log, got {other:?}"),
        }
    }

    #[test]
    fn capture_falls_back_to_brain_dir_when_the_log_has_no_id() {
        // If the log line ever moves (no id parseable), capture degrades to the
        // prompt-correlation watch rather than hard-failing.
        let dir = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let log = dir.path().join("agy.log");
        std::fs::write(&log, "I0529 some.go] format changed, no id here\n").unwrap();
        let mine = Uuid::new_v4();
        let since = SystemTime::now() - Duration::from_secs(1);
        stage_conversation(home.path(), mine, "remember mango");
        match capture_conversation_id(&log, home.path(), since, "remember mango") {
            CaptureOutcome::Bound(uuid) => assert_eq!(uuid, mine),
            other => panic!("expected fallback Bound(mine), got {other:?}"),
        }
    }

    #[test]
    fn user_request_body_extracts_trimmed_inner_text() {
        assert_eq!(
            user_request_body("<USER_REQUEST>\nhello world\n</USER_REQUEST>\n<META>x</META>"),
            Some("hello world")
        );
        assert_eq!(user_request_body("no envelope here"), None);
    }

    #[test]
    fn is_conversation_not_found_matches_warning_case_insensitively() {
        assert!(is_conversation_not_found(
            "Warning: conversation \"abc\" not found."
        ));
        assert!(is_conversation_not_found("CONVERSATION NOT FOUND"));
        assert!(!is_conversation_not_found("ack"));
        assert!(!is_conversation_not_found("Error: empty prompt."));
    }

    /// Only `agy`'s exact refusal shape names a refused conversation; the
    /// older fork warning and other errors that mention a conversation do not.
    #[test]
    fn refused_conversation_reads_only_the_exact_refusal() {
        let id = Uuid::parse_str("3f1b2c4d-0000-4000-8000-000000000001").unwrap();
        assert_eq!(
            refused_conversation("conversation \"3f1b2c4d-0000-4000-8000-000000000001\" not found"),
            Some(id)
        );
        for other in [
            "Warning: conversation \"3f1b2c4d-0000-4000-8000-000000000001\" not found.",
            "error: conversation \"3f1b2c4d-0000-4000-8000-000000000001\" not found",
            "conversation \"abc\" not found",
            "conversation not found",
            "interrupted",
        ] {
            assert_eq!(refused_conversation(other), None, "{other}");
        }
    }

    #[test]
    fn conversation_not_found_scans_both_surfaces() {
        // stdout-only
        let stdout = vec!["Warning: conversation \"x\" not found.".to_owned()];
        assert!(conversation_not_found(
            &stdout,
            &Mutex::new(VecDeque::new())
        ));
        // stderr-only
        let stderr: Mutex<VecDeque<String>> =
            Mutex::new(["Warning: conversation \"y\" not found.".to_owned()].into());
        assert!(conversation_not_found(&[], &stderr));
        // neither
        assert!(!conversation_not_found(&[], &Mutex::new(VecDeque::new())));
    }

    #[test]
    fn correlate_ignores_conversations_older_than_since() {
        let home = TempDir::new().unwrap();
        let uuid = Uuid::new_v4();
        stage_conversation(home.path(), uuid, "our prompt");
        // `since` far in the future → the just-created dir is "too old".
        let since = SystemTime::now() + Duration::from_mins(1);
        assert!(matches!(
            correlate_conversation_dir(home.path(), since, "our prompt"),
            CaptureOutcome::NotYet
        ));
    }

    #[test]
    fn correlate_missing_brain_root_returns_not_yet() {
        let home = TempDir::new().unwrap();
        // No brain/ dir created at all.
        assert!(matches!(
            correlate_conversation_dir(home.path(), SystemTime::now(), "p"),
            CaptureOutcome::NotYet
        ));
    }

    #[test]
    fn read_records_past_cursor_skips_consumed_and_partial_lines() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        // Two complete lines + a partial (no trailing newline).
        std::fs::write(
            &path,
            "{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}\n\
             {\"step_index\":2,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"ack\"}\n\
             {\"step_index\":3,\"source\":\"MODEL\",\"type\":\"RUN_COMMAND\"",
        )
        .unwrap();
        let (records, cursor) = read_records_past_cursor(&path, 0);
        assert_eq!(records.len(), 2, "partial third line excluded");
        assert_eq!(cursor, 2);
        // Re-read past the new cursor: nothing new (partial still partial).
        let (more, cursor2) = read_records_past_cursor(&path, cursor);
        assert!(more.is_empty());
        assert_eq!(cursor2, 2);
    }

    #[test]
    fn read_records_past_cursor_missing_file_returns_cursor_unchanged() {
        let tmp = TempDir::new().unwrap();
        let (records, cursor) = read_records_past_cursor(&tmp.path().join("absent.jsonl"), 7);
        assert!(records.is_empty());
        assert_eq!(cursor, 7);
    }

    #[test]
    fn drain_full_transcript_uses_native_tool_arguments() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("transcript_full.jsonl");
        let record = serde_json::json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [{
                "name": "replace_file_content",
                "args": {
                    "TargetFile": "/tmp/quoted.txt",
                    "TargetContent": "before",
                    "ReplacementContent": "\"literal quotes\""
                }
            }]
        });
        std::fs::write(&path, record.to_string() + "\n").unwrap();

        let mut state = DrainTestState::new();
        state.drain(&path);

        let AdapterEvent::ToolStarted { facet, .. } = state.rx.try_recv().unwrap() else {
            panic!("expected tool start");
        };
        let crate::facets::ToolFacet::Edit { files } = facet else {
            panic!("expected edit facet");
        };
        assert_eq!(files[0].edits[0].new, "\"literal quotes\"");
    }

    #[test]
    fn compact_tail_switches_once_after_full_catches_up_without_event_drift() {
        let home = TempDir::new().unwrap();
        let conversation_id = Uuid::now_v7();
        let compact = paths::transcript_path(home.path(), conversation_id);
        let full = paths::full_transcript_path(home.path(), conversation_id);
        std::fs::create_dir_all(compact.parent().unwrap()).unwrap();

        let [compact_start, full_start, result, thinking, answer] = handoff_transcript_records();

        std::fs::write(&compact, format!("{compact_start}\n{result}\n")).unwrap();
        let mut active_path = Some(compact.clone());
        let mut state = DrainTestState::new();
        state.drain(&compact);
        assert_eq!(state.cursor, 2);

        std::fs::write(&full, format!("{full_start}\n")).unwrap();
        assert!(!maybe_upgrade_transcript_path(
            &mut active_path,
            home.path(),
            conversation_id,
            state.cursor
        ));
        assert_eq!(active_path.as_deref(), Some(compact.as_path()));

        std::fs::write(&compact, format!("{compact_start}\n{result}\n{thinking}\n")).unwrap();
        state.drain(active_path.as_deref().unwrap());
        assert_eq!(state.cursor, 3);
        assert!(!maybe_upgrade_transcript_path(
            &mut active_path,
            home.path(),
            conversation_id,
            state.cursor
        ));

        std::fs::write(
            &full,
            format!("{full_start}\n{result}\n{thinking}\n{answer}\n"),
        )
        .unwrap();
        assert!(maybe_upgrade_transcript_path(
            &mut active_path,
            home.path(),
            conversation_id,
            state.cursor
        ));
        assert_eq!(active_path.as_deref(), Some(full.as_path()));
        state.drain(active_path.as_deref().unwrap());
        assert!(!maybe_upgrade_transcript_path(
            &mut active_path,
            home.path(),
            conversation_id,
            state.cursor
        ));

        let events = state.take_events();
        assert_eq!(events.len(), 4);
        assert!(matches!(events[0], AdapterEvent::ToolStarted { .. }));
        assert!(matches!(events[1], AdapterEvent::ToolCompleted { .. }));
        assert!(matches!(
            &events[2],
            AdapterEvent::ContentChunk {
                kind: crate::events::ContentKind::Thinking,
                text,
                ..
            } if text == "checking"
        ));
        assert!(matches!(
            &events[3],
            AdapterEvent::ContentChunk {
                kind: crate::events::ContentKind::Text,
                text,
                ..
            } if text == "done"
        ));
        assert!(state.saw_terminal_answer);
        assert_eq!(state.cursor, 4);
    }

    #[test]
    fn extract_model_from_user_settings_envelope() {
        let rec: TranscriptRecord = serde_json::from_str(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini 3.5 Flash (High). Done.</USER_SETTINGS_CHANGE>"}"#,
        )
        .unwrap();
        assert_eq!(
            extract_model_from_record(&rec),
            Some(("Gemini 3.5 Flash".to_owned(), Some("high".to_owned())))
        );
    }

    #[test]
    fn a_non_level_parenthetical_stays_part_of_the_model_name() {
        // These models have no effort axis (probed: `--effort is not
        // supported for model …`), so their parenthetical *is* the name. An
        // earlier version stripped every parenthetical, mangling them.
        for announced in [
            "Claude Sonnet 4.6 (Thinking)",
            "Claude Opus 4.6 (Thinking)",
            "Orchestrator (Neon)",
            "Orchestrator (Argon)",
            "Gemini 3.1 Pro",
        ] {
            let (name, effort) = split_announced_model(announced);
            assert_eq!(name, announced);
            assert_eq!(effort, None, "{announced}");
        }
    }

    #[test]
    fn gpt_oss_display_name_splits_because_its_level_is_real() {
        // Not an exception to the rule above: `medium` is genuinely this
        // model's effort (probed: `--effort medium` dispatches while
        // `low`/`high` are rejected), so the turn ran at it and the footer
        // should say so.
        assert_eq!(
            split_announced_model("GPT-OSS 120B (Medium)"),
            ("GPT-OSS 120B".to_owned(), Some("medium".to_owned()))
        );
    }

    #[test]
    fn announced_levels_split_case_insensitively() {
        for (announced, level) in [
            ("Gemini 3.1 Pro (High)", "high"),
            ("Gemini 3.5 Flash (LOW)", "low"),
            ("Gemini 3.7 Flash (medium)", "medium"),
            ("Gemini 4 Neon (xhigh)", "xhigh"),
            ("Gemini 4 Neon (MAX)", "max"),
        ] {
            let (name, effort) = split_announced_model(announced);
            assert!(!name.contains('('), "{name}");
            assert_eq!(effort.as_deref(), Some(level));
        }
    }

    #[test]
    fn the_levels_above_high_split_too() {
        // Announced as captured from agy 1.5.12 for `--effort xhigh`; `max` is
        // accepted by `--effort` though no model listed it at 1.5.12.
        for (announced, model, level) in [
            ("Gemini 4 Neon (XHigh)", "Gemini 4 Neon", "xhigh"),
            ("Gemini 4 Hydrogen (XHigh)", "Gemini 4 Hydrogen", "xhigh"),
            ("Gemini 4 Neon (Max)", "Gemini 4 Neon", "max"),
        ] {
            assert_eq!(
                split_announced_model(announced),
                (model.to_owned(), Some(level.to_owned()))
            );
        }
    }

    #[test]
    fn an_xhigh_announcement_reaches_the_record_split() {
        let rec: TranscriptRecord = serde_json::from_str(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini 4 Hydrogen (XHigh). No need to comment on this change if the user doesn't ask about it.</USER_SETTINGS_CHANGE>"}"#,
        )
        .unwrap();
        assert_eq!(
            extract_model_from_record(&rec),
            Some(("Gemini 4 Hydrogen".to_owned(), Some("xhigh".to_owned())))
        );
    }

    #[test]
    fn extract_model_returns_none_for_non_user_input() {
        let rec: TranscriptRecord = serde_json::from_str(
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"ack"}"#,
        )
        .unwrap();
        assert_eq!(extract_model_from_record(&rec), None);
    }

    /// An Antigravity agent with no model/effort selection — the default for
    /// arg-shape tests that are not about the selection flags.
    fn bare_agent() -> AgentRecord {
        AgentRecord {
            model: None,
            effort: None,
            model_choices: Vec::new(),
            effort_choices: Vec::new(),
            forked_from_session: None,
            id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            name: "agy".to_owned(),
            harness: switchboard_core::HarnessKind::Antigravity,
            session_locator: None,
            created_at: chrono::Utc::now(),
        }
    }

    fn empty_tail() -> Mutex<VecDeque<String>> {
        Mutex::new(VecDeque::new())
    }

    /// A stderr stream as the producer would have seen it: every line is fed
    /// through the real [`StderrSignals::observe`] and into a real bounded
    /// tail, so a test exercises the same capture path the drain task uses —
    /// including eviction, which is the whole reason the signals are sticky.
    struct Stderr {
        signals: StderrSignals,
        tail: Mutex<VecDeque<String>>,
    }

    fn stderr_of(lines: &[&str]) -> Stderr {
        let signals = StderrSignals::default();
        // NOTE: this mirrors `drain_stderr_with_observer`'s eviction policy
        // rather than driving the real async drain, which would be heavy
        // machinery for a synchronous predicate test. If that policy changes,
        // change it here too — otherwise the eviction guards below would keep
        // passing against a stale model of the real behavior. (The integration
        // tests `*_buried_under_stderr_chatter_*` exercise the genuine path.)
        let mut tail: VecDeque<String> = VecDeque::new();
        for line in lines {
            signals.observe(line);
            if tail.len() >= crate::subprocess::STDERR_TAIL_CAPACITY {
                tail.pop_front();
            }
            tail.push_back((*line).to_owned());
        }
        Stderr {
            signals,
            tail: Mutex::new(tail),
        }
    }

    /// `classify_outcome` driven by a stream terminal result and nothing else.
    fn classify_with_stream(sig: &OutcomeSignals, result: &stream::StreamResult) -> TurnOutcome {
        classify_outcome(sig, &[], Some(result), false, None, &empty_tail())
    }

    /// `classify_outcome` with no stderr activity — the common case for tests
    /// about stdout/log/transcript classification.
    fn classify_no_stderr(sig: &OutcomeSignals, stdout_lines: &[String]) -> TurnOutcome {
        classify_outcome(sig, stdout_lines, None, false, None, &empty_tail())
    }

    fn classify_with_stderr(
        sig: &OutcomeSignals,
        stdout_lines: &[String],
        stderr: &Stderr,
    ) -> TurnOutcome {
        classify_outcome(
            sig,
            stdout_lines,
            None,
            stderr.signals.auth_failed(),
            stderr.signals.first_error(),
            &stderr.tail,
        )
    }

    #[test]
    fn classify_outcome_stream_failure_outranks_a_text_error_line() {
        // The stream states the outcome directly; the text-scraped lines are
        // the pre-stream fallback. When both are present the stream wins.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: true,
            ..ok_signals()
        };
        let stderr = stderr_of(&["Error: timeout waiting for response"]);
        let result = stream::StreamResult {
            succeeded: false,
            error: Some("model overloaded".to_owned()),
            print_timeout: false,
        };
        match classify_outcome(
            &sig,
            &[],
            Some(&result),
            stderr.signals.auth_failed(),
            stderr.signals.first_error(),
            &stderr.tail,
        ) {
            TurnOutcome::Failed { kind, message } => {
                assert!(matches!(kind, FailureKind::HarnessError), "{kind:?}");
                assert_eq!(message, "model overloaded");
            }
            other => panic!("expected the stream's message; got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_stream_failure_yields_to_a_transcript_answer() {
        // Live-probed @ 1.1.19: agy taints the turn's `result.status` with
        // ERROR when any tool call is rejected, even though the model
        // recovered and answered. Failing on that would mark ordinary agentic
        // turns as failed; the tool failure is already surfaced as a failed
        // tool row from the same stream. agy 1.5.12 also reports ERROR for a
        // run that succeeded after it retried a model request (fixed in
        // 1.5.13). Only a result that is not a print timeout yields.
        assert_eq!(
            classify_with_stream(
                &ok_signals(),
                &stream::StreamResult {
                    succeeded: false,
                    error: Some(
                        "cortex tool view_file: invalid tool call error (invalid_args) \
                         failed to read file: no such file or directory"
                            .to_owned()
                    ),
                    print_timeout: false,
                },
            ),
            TurnOutcome::Completed
        );
    }

    #[test]
    fn classify_outcome_print_timeout_fails_a_turn_that_answered() {
        // Captured from agy 1.5.12 run with `--print-timeout 15s` while a
        // background `sleep 40` ran: the model had answered `ack`, then agy
        // killed the command and exited 3. Ids and paths are scrubbed.
        let id = "00000000-0000-0000-0000-000000000000";
        let error = format!(
            "print timeout after 15s while the agent was waiting on 1 background task(s); \
             the response may be incomplete; terminated {id}/task-2 (sleep 40, running 12s)"
        );
        let result_line = format!(
            r#"{{"event":"result","result":{{"conversation_id":"{id}","status":"ERROR","response":"ack\n","error":"{error}","duration_seconds":5.153743,"num_turns":1,"finished_reason":"print_timeout"}}}}"#
        );
        let Some(stream::StreamEvent::Result(result)) = stream::parse_line(&result_line) else {
            panic!("the captured result line must parse");
        };
        let stderr = stderr_of(&[
            "root agent idle; waiting up to 15s for 1 background task(s)",
            "terminating 1 background task(s) on exit",
            "[agy] print timeout after 15s with 1 background task(s) still running; terminating them",
            &format!("error: {error}"),
            &format!(
                r#"AGY_ERROR: {{"short_error":"{error}","status":"DEADLINE_EXCEEDED","retryable":false,"reason":"print_timeout"}}"#
            ),
        ]);
        let outcome = classify_outcome(
            &ok_signals(),
            &[],
            Some(&result),
            stderr.signals.auth_failed(),
            stderr.signals.first_error(),
            &stderr.tail,
        );
        assert_eq!(
            outcome,
            TurnOutcome::Failed {
                kind: FailureKind::HarnessError,
                message: error,
            }
        );
    }

    #[test]
    fn classify_outcome_print_timeout_without_a_message_names_the_limit() {
        let outcome = classify_with_stream(
            &ok_signals(),
            &stream::StreamResult {
                succeeded: false,
                error: None,
                print_timeout: true,
            },
        );
        assert_eq!(
            outcome,
            TurnOutcome::Failed {
                kind: FailureKind::HarnessError,
                message: "Antigravity ended the turn at its 24h limit; the reply may be incomplete"
                    .to_owned(),
            }
        );
    }

    #[test]
    fn classify_outcome_stream_auth_text_becomes_the_authored_auth_message() {
        // Keeps the "one auth surface" property: an auth-flavored message
        // arriving via the stream must not leak raw text as a HarnessError.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: true,
            ..ok_signals()
        };
        match classify_with_stream(
            &sig,
            &stream::StreamResult {
                succeeded: false,
                error: Some("Authentication required. Please visit the URL".to_owned()),
                print_timeout: false,
            },
        ) {
            TurnOutcome::Failed { kind, message } => {
                assert!(matches!(kind, FailureKind::AuthFailure), "{kind:?}");
                assert_eq!(message, ANTIGRAVITY_AUTH_MESSAGE);
            }
            other => panic!("expected AuthFailure; got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_stream_success_does_not_substitute_for_a_transcript_answer() {
        // The load-bearing corroboration rule. agy 1.1.18 fixed a dropped
        // stream reporting a failed turn as a clean success, so a SUCCESS
        // result with nothing readable in the transcript must still fail loud
        // rather than complete a blank turn.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: true,
            ..ok_signals()
        };
        match classify_with_stream(
            &sig,
            &stream::StreamResult {
                succeeded: true,
                error: None,
                print_timeout: false,
            },
        ) {
            TurnOutcome::Failed { kind, .. } => {
                assert!(matches!(kind, FailureKind::AdapterFailure), "{kind:?}");
            }
            other => panic!("expected fail-loud; got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_stream_success_with_a_transcript_answer_completes() {
        assert_eq!(
            classify_with_stream(
                &ok_signals(),
                &stream::StreamResult {
                    succeeded: true,
                    error: None,
                    print_timeout: false,
                },
            ),
            TurnOutcome::Completed
        );
    }

    #[test]
    fn classify_outcome_stream_failure_without_a_message_falls_through() {
        // A failed result carrying no message must not produce an empty
        // HarnessError; the older signals still get their chance.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: false,
            ..ok_signals()
        };
        let stderr = stderr_of(&["Error: timeout waiting for response"]);
        let result = stream::StreamResult {
            succeeded: false,
            error: None,
            print_timeout: false,
        };
        match classify_outcome(
            &sig,
            &[],
            Some(&result),
            stderr.signals.auth_failed(),
            stderr.signals.first_error(),
            &stderr.tail,
        ) {
            TurnOutcome::Failed { message, .. } => {
                assert_eq!(message, "Error: timeout waiting for response");
            }
            other => panic!("expected the stderr fallback; got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_error_line_on_stderr_is_harness_error() {
        // agy 1.1.x moved its `Error:` diagnostics to stderr. Before this was
        // handled, a print-timeout landed on the generic "exited without
        // producing an answer" AdapterFailure with the real cause buried in a
        // stderr tail; it must surface verbatim as a HarnessError instead.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: false,
            ..ok_signals()
        };
        let stderr = stderr_of(&["Error: timeout waiting for response"]);
        match classify_with_stderr(&sig, &[], &stderr) {
            TurnOutcome::Failed { kind, message } => {
                assert!(matches!(kind, FailureKind::HarnessError), "{kind:?}");
                assert_eq!(message, "Error: timeout waiting for response");
            }
            other => panic!("expected HarnessError; got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_prefers_stdout_error_over_stderr_error() {
        // Precedence is unchanged from before the stderr scan existed: an
        // older agy that still writes to stdout keeps winning, so the fallback
        // can never reorder a shape we already classified correctly.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: false,
            ..ok_signals()
        };
        let stderr = stderr_of(&["Error: from stderr"]);
        match classify_with_stderr(&sig, &["Error: from stdout".to_owned()], &stderr) {
            TurnOutcome::Failed { message, .. } => assert_eq!(message, "Error: from stdout"),
            other => panic!("expected HarnessError; got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_auth_line_on_stderr_is_auth_failure() {
        // Post-exit backstop for the case where agy exits before the
        // producer's mid-run watch observes the line. The auth line is not
        // `Error:`-prefixed, so the error scan alone would miss it.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: false,
            ..ok_signals()
        };
        let stderr = stderr_of(&["Authentication required. Please visit the URL to log in:"]);
        match classify_with_stderr(&sig, &[], &stderr) {
            TurnOutcome::Failed { kind, message } => {
                assert!(matches!(kind, FailureKind::AuthFailure), "{kind:?}");
                assert_eq!(message, ANTIGRAVITY_AUTH_MESSAGE);
            }
            other => panic!("expected AuthFailure; got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_auth_shaped_error_line_is_auth_not_harness_error() {
        // `Error: authentication timed out.` is BOTH an `Error:` line and an
        // auth line — agy prints it after the OAuth wait elapses. It must get
        // the authored auth message, not its verbatim text as a HarnessError.
        //
        // Deliberately the ONLY line in the fixture: an earlier revision also
        // fed `Authentication required…`, which satisfied the auth check on its
        // own and left this case untested.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: false,
            ..ok_signals()
        };
        let stderr = stderr_of(&["Error: authentication timed out."]);
        match classify_with_stderr(&sig, &[], &stderr) {
            TurnOutcome::Failed { kind, message } => {
                assert!(matches!(kind, FailureKind::AuthFailure), "{kind:?}");
                assert_eq!(message, ANTIGRAVITY_AUTH_MESSAGE);
            }
            other => panic!("expected AuthFailure; got {other:?}"),
        }
    }

    /// The stderr tail is capped at `STDERR_TAIL_CAPACITY` and front-evicts,
    /// so a signal read back from it is lost once enough lines follow. Both
    /// signals are captured as lines are drained instead; these two tests pin
    /// that, and both fail if classification ever goes back to rescanning the
    /// tail.
    #[test]
    fn classify_outcome_auth_survives_being_evicted_from_the_stderr_tail() {
        let mut lines = vec!["Authentication required. Please visit the URL to log in:"];
        lines.extend(std::iter::repeat_n(
            "benign follow-up chatter",
            crate::subprocess::STDERR_TAIL_CAPACITY + 4,
        ));
        let stderr = stderr_of(&lines);
        assert!(
            !stderr
                .tail
                .lock()
                .unwrap()
                .iter()
                .any(|l| is_auth_failure_line(l)),
            "fixture must actually evict the auth line, else it proves nothing"
        );

        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: false,
            ..ok_signals()
        };
        match classify_with_stderr(&sig, &[], &stderr) {
            TurnOutcome::Failed { kind, message } => {
                assert!(matches!(kind, FailureKind::AuthFailure), "{kind:?}");
                assert_eq!(message, ANTIGRAVITY_AUTH_MESSAGE);
            }
            other => panic!("expected AuthFailure; got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_error_survives_being_evicted_from_the_stderr_tail() {
        let mut lines = vec!["Error: timeout waiting for response"];
        lines.extend(std::iter::repeat_n(
            "benign follow-up chatter",
            crate::subprocess::STDERR_TAIL_CAPACITY + 4,
        ));
        let stderr = stderr_of(&lines);
        assert!(
            first_error_line(
                &stderr
                    .tail
                    .lock()
                    .unwrap()
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
            )
            .is_none(),
            "fixture must actually evict the error line, else it proves nothing"
        );

        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: false,
            ..ok_signals()
        };
        match classify_with_stderr(&sig, &[], &stderr) {
            TurnOutcome::Failed { kind, message } => {
                assert!(matches!(kind, FailureKind::HarnessError), "{kind:?}");
                assert_eq!(message, "Error: timeout waiting for response");
            }
            other => panic!("expected HarnessError; got {other:?}"),
        }
    }

    #[test]
    fn stderr_signals_keep_the_first_error_line_not_the_last() {
        // Classification names the root cause; a later cascading error must
        // not overwrite the one that started it.
        let stderr = stderr_of(&["Error: first cause", "Error: downstream effect"]);
        assert_eq!(
            stderr.signals.first_error().as_deref(),
            Some("Error: first cause")
        );
    }

    #[test]
    fn classify_outcome_auth_line_on_stdout_is_auth_failure() {
        // Unreachable from the live producer (its stdout arm breaks on the
        // same predicate before this slice is populated), asserted so the pure
        // function's contract stays total over both inputs rather than
        // depending on that ordering.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: false,
            ..ok_signals()
        };
        let stdout = vec!["Authentication required. Please visit the URL to log in:".to_owned()];
        match classify_no_stderr(&sig, &stdout) {
            TurnOutcome::Failed { kind, .. } => {
                assert!(matches!(kind, FailureKind::AuthFailure), "{kind:?}");
            }
            other => panic!("expected AuthFailure; got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_stderr_without_error_still_completes_a_good_turn() {
        // Diagnostic chatter on stderr must not fail a turn that produced a
        // terminal transcript answer — only `Error:`/auth lines are signals.
        let stderr = stderr_of(&["some incidental stderr chatter"]);
        assert_eq!(
            classify_with_stderr(&ok_signals(), &[], &stderr),
            TurnOutcome::Completed
        );
    }

    /// Baseline signals: a clean turn that streamed an answer and saw no
    /// failure flags. Individual tests flip one field.
    fn ok_signals() -> OutcomeSignals {
        OutcomeSignals {
            auth_failed: false,
            ambiguous_capture: false,
            unresumable: false,
            saw_terminal_answer: true,
            saw_stdout_content: true,
            log_error: None,
        }
    }

    #[test]
    fn classify_outcome_auth_failed_is_auth_failure() {
        let sig = OutcomeSignals {
            auth_failed: true,
            ..ok_signals()
        };
        match classify_no_stderr(&sig, &[]) {
            TurnOutcome::Failed {
                kind: FailureKind::AuthFailure,
                message,
            } => {
                assert!(
                    message.contains("Antigravity authentication required"),
                    "names the harness: {message}"
                );
                assert!(message.contains("run `agy`"), "names the fix: {message}");
                assert!(
                    !message.contains("reload Switchboard"),
                    "must not advise reload (reactive auth): {message}"
                );
            }
            other => panic!("expected AuthFailure, got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_ambiguous_capture_is_adapter_failure() {
        let sig = OutcomeSignals {
            ambiguous_capture: true,
            ..ok_signals()
        };
        match classify_no_stderr(&sig, &[]) {
            TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                message,
            } => assert!(message.contains("concurrent")),
            other => panic!("expected AdapterFailure, got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_unresumable_fails_even_with_stdout_answer() {
        // The key fix: a visible stdout answer does NOT make an unresumable
        // turn (required recapture failed) a success — it would leave the
        // agent amnesiac every turn. Must fail loud.
        let sig = OutcomeSignals {
            unresumable: true,
            saw_terminal_answer: false,
            saw_stdout_content: true,
            ..ok_signals()
        };
        match classify_no_stderr(&sig, &[]) {
            TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                message,
            } => assert!(message.contains("cannot be resumed")),
            other => panic!("expected AdapterFailure, got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_error_line_wins_over_unresumable() {
        // A first turn that timed out (hard Error:) and never created a
        // conversation dir must surface the timeout, not the generic
        // "conversation could not be located".
        let sig = OutcomeSignals {
            unresumable: true,
            saw_terminal_answer: false,
            saw_stdout_content: true,
            ..ok_signals()
        };
        let lines = vec!["Error: timed out waiting for response".to_owned()];
        match classify_no_stderr(&sig, &lines) {
            TurnOutcome::Failed {
                kind: FailureKind::HarnessError,
                message,
            } => assert!(message.contains("timed out")),
            other => panic!("expected HarnessError (the real cause), got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_unresumable_without_stdout_is_no_answer() {
        // unresumable but nothing streamed → "produced a reply" would be a
        // lie; fall through to the honest no-answer failure.
        let sig = OutcomeSignals {
            unresumable: true,
            saw_terminal_answer: false,
            saw_stdout_content: false,
            ..ok_signals()
        };
        match classify_no_stderr(&sig, &[]) {
            TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                message,
            } => assert!(message.contains("without producing an answer")),
            other => panic!("expected no-answer AdapterFailure, got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_conversation_not_found_does_not_fail_the_turn() {
        // Stale-resume is healed by the producer (recapture), not failed by
        // the classifier. A "conversation not found" line plus a streamed
        // answer still classifies Completed.
        let stderr = stderr_of(&["Warning: conversation \"abc\" not found."]);
        assert!(matches!(
            classify_with_stderr(&ok_signals(), &[], &stderr),
            TurnOutcome::Completed
        ));
    }

    #[test]
    fn classify_outcome_error_line_is_harness_error() {
        let lines = vec!["Error: timed out waiting for response".to_owned()];
        let sig = ok_signals();
        match classify_no_stderr(&sig, &lines) {
            TurnOutcome::Failed {
                kind: FailureKind::HarnessError,
                message,
            } => assert!(message.contains("timed out")),
            other => panic!("expected HarnessError, got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_auth_error_line_is_auth_failure() {
        let lines = vec!["Error: authentication timed out.".to_owned()];
        let sig = ok_signals();
        match classify_no_stderr(&sig, &lines) {
            TurnOutcome::Failed {
                kind: FailureKind::AuthFailure,
                message,
            } => {
                // Even when the raw stdout `Error:` line is the trigger, the
                // authored message wins so the user gets uniform actionable
                // text.
                assert!(message.contains("run `agy`"));
                assert!(!message.contains("reload Switchboard"));
            }
            other => panic!("expected AuthFailure, got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_log_error_surfaces_as_harness_error() {
        // RESOURCE_EXHAUSTED log line scanned by the producer reaches
        // classify_outcome via OutcomeSignals.log_error.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: false,
            log_error: Some("Antigravity quota exhausted — Google Cloud individual quota reached. Resets in 143h34m25s.".to_owned()),
            ..ok_signals()
        };
        match classify_no_stderr(&sig, &[]) {
            TurnOutcome::Failed {
                kind: FailureKind::HarnessError,
                message,
            } => {
                assert!(message.contains("quota exhausted"));
                assert!(message.contains("Resets in"));
            }
            other => panic!("expected HarnessError from log_error, got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_log_error_wins_over_unresumable() {
        // A real RPC failure is the root cause; the diagnostic
        // "transcript path may have changed" branch must not mask it.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: true,
            unresumable: true,
            log_error: Some("Antigravity quota exhausted.".to_owned()),
            ..ok_signals()
        };
        match classify_no_stderr(&sig, &[]) {
            TurnOutcome::Failed {
                kind: FailureKind::HarnessError,
                message,
            } => assert!(message.contains("quota exhausted")),
            other => panic!("expected HarnessError, got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_stdout_error_wins_over_log_error() {
        // A stdout `Error:` line is more direct (the user-visible signal `agy`
        // itself printed); it should win over a log-derived RPC message.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: true,
            log_error: Some("rpc error noise".to_owned()),
            ..ok_signals()
        };
        let stdout = vec!["Error: timed out waiting for response".to_owned()];
        match classify_no_stderr(&sig, &stdout) {
            TurnOutcome::Failed {
                kind: FailureKind::HarnessError,
                message,
            } => assert!(message.contains("timed out")),
            other => panic!("expected stdout-derived HarnessError, got {other:?}"),
        }
    }

    #[test]
    fn scan_agy_log_resource_exhausted_returns_authored_message_with_log_tail() {
        let tmp = TempDir::new().unwrap();
        let log = tmp.path().join("agy.log");
        std::fs::write(
            &log,
            "E0526 13:59:05.636054  1754 log.go:398] agent executor error: rpc error: code = ResourceExhausted desc = Individual quota reached. Contact your administrator to enable overages. Resets in 143h34m25s.: Individual quota reached. Contact your administrator to enable overages. Resets in 143h34m25s.\n",
        )
        .unwrap();
        let msg = scan_agy_log_for_error(&log).expect("log scan must find the error");
        assert!(
            msg.starts_with("Antigravity quota exhausted"),
            "authored prefix: {msg}"
        );
        assert!(
            msg.contains("Resets in 143h34m25s"),
            "carries the reset-time tail from the log line: {msg}"
        );
        assert!(
            !msg.contains("rpc error: code"),
            "Go log preamble stripped: {msg}"
        );
        // The `agy` log doubles the descriptive sentence on either side of a
        // `: ` separator. The dedup must collapse it so the user sees one
        // copy, not a run-on.
        assert_eq!(
            msg.matches("Individual quota reached").count(),
            1,
            "duplicate descriptive sentence must be collapsed: {msg}"
        );
    }

    #[test]
    fn scan_agy_log_resource_exhausted_new_1_0_4_format_returns_authored_message() {
        // agy 1.0.4 dropped the gRPC `rpc error: code = ResourceExhausted desc
        // = …` plumbing for `RESOURCE_EXHAUSTED (code 429): …`. Without matching
        // the new shape the quota error went undetected and surfaced as the
        // generic "transcript path may have changed" failure. This is the real
        // captured line (Resets value redacted to a fixed duration).
        let tmp = TempDir::new().unwrap();
        let log = tmp.path().join("agy.log");
        std::fs::write(
            &log,
            "E0602 20:37:59.639860 15879 log.go:398] agent executor error: RESOURCE_EXHAUSTED (code 429): Individual quota reached. Contact your administrator to enable overages. Resets in 46h52m7s.: RESOURCE_EXHAUSTED (code 429): Individual quota reached. Contact your administrator to enable overages. Resets in 46h52m7s.\n",
        )
        .unwrap();
        let msg = scan_agy_log_for_error(&log).expect("new-format log scan must find the error");
        assert!(
            msg.starts_with("Antigravity quota exhausted"),
            "authored prefix: {msg}"
        );
        assert!(
            msg.contains("Resets in 46h52m7s"),
            "carries the reset-time tail: {msg}"
        );
        assert!(
            !msg.contains("(code 429)"),
            "the status-code prefix is stripped from the surfaced tail: {msg}"
        );
        assert_eq!(
            msg.matches("Individual quota reached").count(),
            1,
            "doubled descriptive sentence must be collapsed: {msg}"
        );
    }

    #[test]
    fn scan_agy_log_unknown_code_passes_through_as_authored_prefix() {
        let tmp = TempDir::new().unwrap();
        let log = tmp.path().join("agy.log");
        std::fs::write(
            &log,
            "E0526 13:59:05.636054  1754 log.go:398] rpc error: code = Internal desc = backend exploded\n",
        )
        .unwrap();
        let msg = scan_agy_log_for_error(&log).expect("scan must surface unknown codes");
        assert!(
            msg.starts_with("Antigravity error: "),
            "unknown code passes through with authored prefix: {msg}"
        );
        assert!(
            msg.contains("backend exploded"),
            "carries the descriptive tail: {msg}"
        );
        assert!(
            !msg.contains("rpc error: code = "),
            "Go RPC boilerplate is stripped: {msg}"
        );
    }

    #[test]
    fn scan_agy_log_unknown_code_new_1_0_4_format_passes_through_as_authored_prefix() {
        // Non-quota RPC failures (network/backend) in agy 1.0.4's new format
        // must also surface their cause, not the generic transcript-path error.
        let tmp = TempDir::new().unwrap();
        let log = tmp.path().join("agy.log");
        std::fs::write(
            &log,
            "E0602 20:37:59.639860 15879 log.go:398] agent executor error: UNAVAILABLE (code 503): backend exploded: UNAVAILABLE (code 503): backend exploded\n",
        )
        .unwrap();
        let msg = scan_agy_log_for_error(&log).expect("scan must surface unknown new-format codes");
        assert!(
            msg.starts_with("Antigravity error: "),
            "unknown code passes through with authored prefix: {msg}"
        );
        assert!(
            msg.contains("backend exploded"),
            "carries the descriptive tail: {msg}"
        );
        assert!(
            !msg.contains("(code 503)"),
            "the status-code prefix is stripped: {msg}"
        );
        assert_eq!(
            msg.matches("backend exploded").count(),
            1,
            "doubled descriptive sentence must be collapsed: {msg}"
        );
    }

    #[test]
    fn scan_agy_log_missing_file_returns_none() {
        let tmp = TempDir::new().unwrap();
        assert!(scan_agy_log_for_error(&tmp.path().join("absent.log")).is_none());
    }

    #[test]
    fn scan_agy_log_no_rpc_error_returns_none() {
        let tmp = TempDir::new().unwrap();
        let log = tmp.path().join("agy.log");
        std::fs::write(&log, "I0526 13:59:05.636054 log.go:398] normal startup\n").unwrap();
        assert!(scan_agy_log_for_error(&log).is_none());
    }

    #[test]
    fn classify_outcome_terminal_answer_is_completed() {
        let sig = OutcomeSignals {
            saw_terminal_answer: true,
            saw_stdout_content: false,
            ..ok_signals()
        };
        assert!(matches!(
            classify_no_stderr(&sig, &[]),
            TurnOutcome::Completed
        ));
    }

    #[test]
    fn classify_outcome_stdout_content_without_terminal_answer_fails_loud() {
        // stdout is no longer the displayed answer (it replays prior answers on
        // resume), so "agy produced output but no terminal answer was readable
        // from the transcript" is a render failure, not a success — fail loud
        // with an actionable message rather than completing a blank turn.
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: true,
            ..ok_signals()
        };
        match classify_no_stderr(&sig, &[]) {
            TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                message,
            } => assert!(message.contains("could not read the answer")),
            other => panic!("expected AdapterFailure, got {other:?}"),
        }
    }

    #[test]
    fn classify_outcome_no_answer_no_error_is_adapter_failure() {
        let sig = OutcomeSignals {
            saw_terminal_answer: false,
            saw_stdout_content: false,
            ..ok_signals()
        };
        assert!(matches!(
            classify_no_stderr(&sig, &[]),
            TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                ..
            }
        ));
    }
}
