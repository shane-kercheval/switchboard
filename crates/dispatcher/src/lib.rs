//! Switchboard dispatcher — drives harness adapters via one actor task per agent.
//!
//! # Concurrency model & alternatives considered
//!
//! Each agent is served by a single long-lived **actor task** that owns all of
//! that agent's mutable state in its local scope — a FIFO backlog, the running
//! turn's cancellation handle, and an app-injected dispatch-context builder.
//! The actor is reached only through an `mpsc` **command channel**; the
//! `Dispatcher` itself holds nothing but a `Mutex<HashMap<AgentId, AgentSlot>>`
//! of those senders (an `AgentSlot` is `Active(sender)`, `Closing` — the
//! resurrection guard during teardown — or `Removed`, the same guard made
//! permanent for a deleted agent).
//!
//! Because a single task is the sole consumer of an agent's work, **"one turn
//! in flight per agent" is structural** — there is no status flag, no RAII
//! idle-guard, and no terminal→next-turn handoff to coordinate (a single
//! consumer that pops-or-parks cannot race itself). The queue is just the
//! actor's backlog. This was chosen over a shared per-agent state map (status
//! flag + guard + a hand-written atomic handoff) precisely because the handoff
//! was a TOCTOU against concurrent sends; the actor deletes that surface
//! rather than guarding it. The cost is that the actor must **multiplex control
//! commands against the running turn's event stream via `select!`** so that
//! cancel/remove/shutdown act promptly mid-turn rather than queuing behind the
//! turn — that multiplexing is the one load-bearing concurrency surface here.
//!
//! **Cancellation is out-of-band by necessity:** a running turn must be
//! interruptible, so cancel cannot sit in the FIFO behind it — it is a
//! `select!` arm that fires the running turn's `CancellationToken`. The adapter
//! (which owns the harness-specific kill) ends its stream without a terminal;
//! the actor synthesizes `TurnEnd { Cancelled { source } }` from the source it
//! recorded. A cancel with no turn live, or after the turn's terminal was
//! observed, is a no-op.
//!
//! **Wire contract:** `send_message` returns a `MessageId` immediately (the
//! send is *accepted*, not necessarily started). The `turn_id` is delivered on
//! the `TurnStart` event, which carries the originating `message_id` for
//! correlation. A send that fails before any turn starts surfaces as
//! `MessageFailed`. The dispatcher emits `AgentIdle` when the actor parks with
//! an empty backlog. It emits no idle event between queued turns, when answering
//! a query while idle, or when shutting the actor down.
//!
//! **Two kinds of work, one actor.** Besides sends, an agent can be asked to
//! **compact its own conversation** ([`Dispatcher::compact_agent`]). A compaction
//! rides the same backlog, the same `select!` drain, and the same cancellation
//! and terminal machinery as a send — that reuse is the point, since none of
//! that behavior differs. What differs is that a compaction is not
//! *conversational*: it carries no prompt, writes **nothing** to the journal, and
//! has no text to forward. [`TurnKind`] is the single discriminator every one of
//! those divergences branches on.
//!
//! **Opt-in per-send completion signal.** A caller that needs to *await* a
//! specific send's outcome (the workflow runtime, the cross-agent forward
//! resolver) uses [`Dispatcher::send_message_awaiting_completion`], which hands
//! back a [`oneshot::Receiver<CompletionResult>`]. The signal fires **exactly
//! once**, when that send's turn reaches a terminal state, carrying the same
//! [`TurnOutcome`] the actor used for the terminal `TurnEnd` it emitted (or
//! synthesized) **plus the turn's captured text output**. A per-send `oneshot`
//! is the minimal primitive here: the caller holds the handle at send time and
//! there is exactly one awaiter per send, so — unlike a `turn_id`-keyed
//! broadcast/watch — there is no keying, no cleanup, and no missed-event window.
//! It fires at *every* terminal-synthesis point (normal terminal, synthesized
//! cancel, force-failed locator persist, journal/dispatch failure, and a stream
//! that ends with neither terminal nor cancel — which now synthesizes a `Failed`
//! terminal for awaited *and* non-awaited sends alike, one truncation semantics
//! for both), so an awaited send can never hang. A dropped `Receiver` (caller
//! stopped awaiting) is ignored, exactly as the actor ignores any other dropped
//! reply channel.
//!
//! **Per-agent current-turn wait.** A second, distinct await primitive serves
//! the *manual* cross-agent forward: [`Dispatcher::wait_for_current_turn`]
//! resolves when an agent's already-running turn reaches its terminal (or
//! immediately, [`CurrentTurnWait::Idle`], if the agent is idle). Unlike the
//! per-send signal above, the waiter never dispatched that turn — the manual
//! forward references an agent whose turn the user kicked off from an *earlier*
//! compose send (`completion = None`), so there is no per-send handle to it. It
//! still carries the turn's captured text on a `Completed` terminal — because the
//! actor captures every turn's text from its start (not only awaited sends), a
//! waiter that registers mid-turn gets the whole output without a disk read. Disk
//! is read only for an agent that was already *idle* at wait time (no live turn to
//! capture). Both primitives fire at the same terminal-synthesis points — a turn
//! resolves all its awaiters together via [`TurnAwaiters`].
//!
//! **The signal resolves at the turn's terminal, not when the agent is next
//! re-dispatchable** — it fires the instant the terminal is observed, so the
//! forwarded text is available with minimal latency, while the actor then keeps
//! draining post-terminal adapter events (for some harnesses a session-file read,
//! not microseconds) before it parks. To keep a back-to-back same-agent
//! `send`→await→`send` from spuriously failing in that window, the `FailFast`
//! enqueue path **accepts** a send that arrives once the current turn is terminal
//! and nothing else is queued (it runs when drain finishes); it returns `Busy`
//! only for genuine contention — a turn still mid-flight, or other work already
//! queued. So a caller may re-dispatch to a just-awaited agent immediately after
//! its completion without awaiting `AgentIdle`, and `Busy` still means a real
//! conflict (the workflow "contention = step failure" rule holds).
//!
//! **Why the payload carries captured text, not a turn id (decision #7).** The
//! awaited turn's text is accumulated by the actor from the live stream (the
//! `Text`-kind `ContentChunk`s it already drains) and delivered in the
//! `CompletionResult`, so a forward/aggregate consumer never reads it back from
//! disk. This sidesteps identity entirely: the dispatcher's `turn_id` is **not**
//! joinable to the harness session file's own turn ids (they are different id
//! spaces — `desktop/src-tauri` correlates them only positionally), and the one stable
//! per-turn key that does exist (`hydration_key`) is absent for some harnesses.
//! "Hold a `turn_id`, then find the matching turn on disk" therefore cannot work
//! for the just-awaited turn; capturing the text at completion is the only
//! reliable source. Text is accumulated for **every** turn from its start (one
//! bounded `String` per in-flight turn): a manual forward's current-turn waiter
//! registers *mid-turn* and would otherwise miss the prefix, and the same capture
//! removes the disk-flush race the manual path would hit reading a just-finished
//! turn off disk. (An earlier design captured only for awaited sends; that left
//! the manual path reading disk, which could return a *stale* earlier turn when
//! the just-finished one had not flushed — so capture is now unconditional.)
//!
//! The `EventEmitter` trait keeps the dispatcher unit-testable without a Tauri
//! app — `RecordingEmitter` collects emissions (and offers an async wait) for
//! assertions; production wiring (in `desktop/src-tauri`) provides a Tauri-backed
//! implementation.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use futures::StreamExt;
use switchboard_core::{
    AgentId, AgentRecord, Attachment, SendId, SessionLocator, render_prompt_with_attachments,
};
use switchboard_harness::{
    AdapterEvent, AnnouncedSendKind, CancelSource, ContextWindowSource, DispatchOptions,
    EventStream, FailureKind, HarnessAdapter, MessageFailureKind, MessageId, NormalizedEvent,
    RateLimitSource, SessionInventory, SessionMetaSource, TextCapture, TurnId, TurnOutcome,
    TurnSpend, check_prompt_size,
};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// How long a dispatch waits for the login-shell PATH before proceeding on the
/// best-guess one.
///
/// **Accepted residual:** on a machine whose shell startup is slower than this —
/// the login-restore case the PATH capture exists for — the turn runs against
/// the fallback PATH anyway, and an agent shelling out to something outside the
/// well-known install directories can fail mid-turn. The alternative is blocking
/// Send for the full capture timeout, which is the behavior the non-blocking
/// PATH redesign removed. Captures normally complete in under a second, so this
/// costs nothing outside that window.
const DISPATCH_PATH_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// How a dispatch learns the harness PATH has settled.
///
/// Injectable because the alternative is untestable in practice: the real
/// implementation reads a process-global resolver and blocks on the developer's
/// login shell, so a test of the *call site* would depend on ambient shell speed
/// and would perturb every sibling test through the shared global. With this,
/// a test holds readiness at `Capturing`, observes that no dispatch has begun,
/// publishes a settled value, and observes that it proceeds — deterministically.
type PathReadiness = Arc<
    dyn Fn() -> futures::future::BoxFuture<'static, switchboard_harness::subprocess::PathSource>
        + Send
        + Sync,
>;

/// Process-wide readiness source. A test swaps it for a controllable one via
/// [`set_path_readiness_for_test`] and restores it on drop.
static PATH_READINESS: Mutex<Option<PathReadiness>> = Mutex::new(None);

async fn path_readiness() -> switchboard_harness::subprocess::PathSource {
    let injected = PATH_READINESS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    match injected {
        Some(readiness) => readiness().await,
        None => switchboard_harness::subprocess::ensure_path_settled(DISPATCH_PATH_WAIT).await,
    }
}

/// Install a readiness source for the duration of the returned guard.
///
/// Test-only in practice, but `pub` so integration tests (a separate crate) can
/// reach it. The source is process-global: while the guard lives, *every* turn
/// in the process reads it — including turns run by concurrently-executing
/// sibling tests in the same binary. An injected source must therefore tolerate
/// foreign callers (hand out shared, non-consuming readiness — a watch channel,
/// never a one-shot), and only one guard may be live at a time: dropping
/// restores the default source, not a previously-injected one.
#[must_use]
pub fn set_path_readiness_for_test(readiness: PathReadiness) -> PathReadinessGuard {
    *PATH_READINESS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(readiness);
    PathReadinessGuard
}

/// Restores the real readiness source on drop, including on an unwind — a test
/// that panicked while holding an injected source would otherwise leave every
/// later test dispatching against it.
#[derive(Debug)]
pub struct PathReadinessGuard;

impl Drop for PathReadinessGuard {
    fn drop(&mut self) {
        *PATH_READINESS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// A message accepted into an agent's queue (or run immediately). Carries only
/// what cannot be recomputed when the turn finally starts — the adapter, cwd,
/// emitter, options, and journal are rebuilt by the actor's
/// [`DispatchContextFactory`] at start time, so per-dispatch state is never
/// frozen at enqueue.
///
/// Not `Clone`: it owns the optional one-shot completion sender, which is
/// single-consumer by construction. The item is *moved* through the backlog and
/// into `run_turn`; nothing duplicates it.
#[derive(Debug)]
struct WorkItem {
    message_id: MessageId,
    send_id: SendId,
    payload: WorkPayload,
    /// Model/effort selected when the user submitted this send. Unlike the
    /// locator and other agent state, these values are intent attached to the
    /// queued work and must not change if the agent switches selections before
    /// the backlog reaches it.
    selection: Option<SelectionSnapshot>,
    /// Set only for sends made via [`Dispatcher::send_message_awaiting_completion`].
    /// The actor fires it once when this send's turn reaches a terminal state.
    /// `None` for the compose-bar path — that path allocates no completion channel
    /// and accumulates no text. The awaitable path is `FailFast`, normally
    /// dispatched immediately; but the post-terminal-drain accept (see the
    /// `FailFast` enqueue arm) can briefly queue such an item, so the contract
    /// "an accepted awaitable always resolves" is upheld by **every** backlog-drop
    /// path firing this completion with a synthesized `Cancelled` terminal before
    /// discarding the item (see [`resolve_dropped_completion`]) — never a silent
    /// drop that would leave the awaiter on a `RecvError`.
    completion: Option<oneshot::Sender<CompletionResult>>,
}

/// What a work item asks the agent to do.
///
/// An enum rather than a nullable `prompt` beside a flag: the actor must treat a
/// compaction differently at several points in a turn's lifecycle, and every one
/// of them should be a match the compiler checks rather than a condition someone
/// can forget to write.
#[derive(Debug)]
enum WorkPayload {
    /// A user-initiated send — the ordinary conversational turn.
    Send {
        /// The **clean** prompt (no attachment footer). The agent-facing footer
        /// is rendered from `attachments` at dispatch time, so the queued item
        /// stays the user's literal text.
        prompt: String,
        attachments: Vec<Attachment>,
        /// Emit a live [`NormalizedEvent::UserMessage`] for this send once it is
        /// durable (after `record_send` succeeds, before `TurnStart`). Set for
        /// backend-originated sends (a workflow `send`) that have no frontend
        /// optimistic user turn; `false` for the compose-bar path, which renders
        /// its user turn optimistically. Emitting at the journal boundary keeps
        /// the live user message identical to the reloaded journal view by
        /// construction.
        emit_user_message: bool,
        /// Emit [`NormalizedEvent::SendAccepted`] when the actor admits this
        /// send, before its turn starts. Set for a send another client made,
        /// so the window can show it queued and cancel it like its own.
        announce_accepted: bool,
    },
    /// Ask the harness to compact the agent's **own existing conversation**.
    /// Carries no prompt and no attachments — it is not something the user said,
    /// and nothing about it is journaled. `announce_accepted` as for a send: a
    /// compaction another client asked for is announced at admission, with
    /// its kind, so the window shows the compaction row it would show for
    /// its own.
    Compact { announce_accepted: bool },
    /// Ask the harness what is occupying the agent's context window. Like
    /// `Compact` it carries no prompt and journals nothing; unlike it, it costs
    /// nothing and changes nothing — but it still writes to the session file, so
    /// it must serialize with turns under the same lock and therefore runs
    /// through the actor rather than beside it.
    ContextReport,
}

impl WorkPayload {
    fn kind(&self) -> TurnKind {
        match self {
            Self::Send { .. } => TurnKind::Send,
            Self::Compact { .. } => TurnKind::Compaction,
            Self::ContextReport => TurnKind::ContextReport,
        }
    }
}

/// What a turn is doing — the classification an observer can read without the
/// work item's payload.
///
/// The maintenance kinds are real turns through the actor: they queue, stream,
/// cancel, and terminate exactly like a send. They are simply **not
/// conversational** — no prompt, nothing journaled, no forwardable text — so
/// every place that must tell them apart from a send branches on this rather
/// than on the presence of a prompt.
///
/// `Compaction` and `ContextReport` behave identically everywhere in the
/// dispatcher; they are separate variants because an observer needs to say
/// which one an agent is busy with, and because a single "maintenance" variant
/// would make that unanswerable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnKind {
    Send,
    Compaction,
    ContextReport,
}

/// The model/effort-dependent part of an agent record captured for one send.
/// Ephemeral by design: it rides only in the in-memory queue; durable history
/// records the harness-reported model/effort on the resulting turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectionSnapshot {
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// Delivered once, when an awaited send's turn reaches a terminal state, over
/// the channel returned by [`Dispatcher::send_message_awaiting_completion`].
///
/// `text` is the turn's accumulated `Text`-kind output (no `Thinking`, no tool
/// output) for a `Completed` turn; it is empty for `Failed`/`Cancelled` turns,
/// which produce no forwardable output. See the module doc for why this is
/// captured from the live stream rather than re-derived from disk (decision #7).
#[derive(Debug, Clone, PartialEq)]
pub struct CompletionResult {
    pub outcome: TurnOutcome,
    pub text: String,
}

/// The set of awaiters a turn must resolve **exactly once** when it reaches a
/// terminal state, bundled so every terminal-synthesis path fires all of them
/// together (the centralization that keeps a new terminal path from
/// emit-or-journal-but-forget-to-fire). Two kinds ride the same terminal:
///
/// - `completion` — the per-send handle (outcome + captured text). At most
///   one, set at send time only for `send_message_awaiting_completion`.
/// - `current_turn` — per-agent [`Command::WaitForCurrentTurn`] waiters
///   registered *mid-turn* (the manual forward's source wait). Carry the same
///   captured text as the completion handle. Any number can register against
///   one running turn.
#[derive(Default)]
struct TurnAwaiters {
    completion: Option<oneshot::Sender<CompletionResult>>,
    current_turn: Vec<oneshot::Sender<CurrentTurnWait>>,
}

impl TurnAwaiters {
    /// Fire every awaiter exactly once with this terminal `outcome` and captured
    /// `text` (empty for a non-completed turn). A single turn can carry **both** a
    /// completion handle (a workflow dispatched this agent) and current-turn
    /// waiters (a manual forward references it), so both kinds get the text — the
    /// completion side must not consume it by move and leave the waiters textless.
    /// Senders are taken / drained, so a second call is a no-op; a dropped
    /// receiver makes `send` return `Err`, which is ignored — consistent with how
    /// the actor treats every other dropped reply channel.
    fn fire(&mut self, outcome: &TurnOutcome, text: &str) {
        if let Some(tx) = self.completion.take() {
            let _ = tx.send(CompletionResult {
                outcome: outcome.clone(),
                text: text.to_owned(),
            });
        }
        for tx in self.current_turn.drain(..) {
            let _ = tx.send(CurrentTurnWait::Terminal {
                outcome: outcome.clone(),
                text: text.to_owned(),
            });
        }
    }
}

/// Result of [`Dispatcher::send_message_awaiting_completion`]. Modelled as an
/// enum (rather than `(SendOutcome, Option<Receiver>)`) so a caller cannot
/// confuse "the agent was busy, nothing was queued" with "queued, awaiting
/// completion": the completion handle exists **only** on the `Accepted` arm,
/// minted only once acceptance is certain.
#[must_use]
pub enum AwaitableSendOutcome {
    /// The send was accepted. `completion` resolves when the turn terminates.
    Accepted {
        message_id: MessageId,
        completion: oneshot::Receiver<CompletionResult>,
    },
    /// `FailFast` was requested and the agent was busy; nothing was enqueued and
    /// there is no completion handle to await.
    Busy,
}

/// Result of [`Dispatcher::wait_for_current_turn`] — the per-agent
/// "await this agent's current in-flight turn's terminal" capability used by the
/// manual cross-agent forward.
///
/// Like the per-send [`CompletionResult`], this carries the turn's captured
/// text — but for a turn the waiter never dispatched (the manual forward
/// references an agent whose turn the user kicked off from an *earlier* compose
/// send, so there is no per-send handle to it). Because the waiter registers
/// *mid-turn*, the dispatcher accumulates every turn's text from its start (not
/// only awaited sends), so a `Terminal { Completed }` carries the **whole**
/// turn's output live — no disk read, no flush race. Disk is read only for an
/// `Idle` source (no live turn to capture; its file is already settled).
#[derive(Debug, Clone, PartialEq)]
pub enum CurrentTurnWait {
    /// **There is no conversational turn to capture — read disk.** The agent was
    /// idle (or between queued turns, or never dispatched), so its latest
    /// completed output is settled on disk; or the turn the waiter bound to was a
    /// compaction, which produces no text and is therefore not a source of
    /// forwardable output at all.
    ///
    /// For a compaction the actor holds this answer until that compaction's
    /// stream has drained, which guarantees exactly one thing: **the compaction
    /// itself has finished writing.** It is not a snapshot of the agent's history
    /// at the moment of reading. The actor may begin queued work the instant this
    /// is sent — it flushes these replies before advancing its backlog, but
    /// nothing orders the caller's read against the *next* turn's writes — so a
    /// reader delayed long enough can observe a later turn's output instead.
    ///
    /// That residual is accepted for v1, on the same terms as (and in addition
    /// to) the binding race documented on
    /// [`Dispatcher::wait_for_current_turn`]: the caller forwards a later answer
    /// rather than the intended one, and no data is lost. The binding race is
    /// about which turn the *request* attaches to; this one happens after
    /// attaching, on the read. Closing it properly means ordering the read ahead
    /// of the agent's next work — a lock taken at read time is not enough, since
    /// the queued turn may already have taken it and finished.
    Idle,
    /// The agent had an in-flight turn, which reached this terminal outcome.
    /// `text` is the turn's captured `Text`-kind output for a `Completed`
    /// outcome (empty for `Failed` / `Cancelled`, which the manual forward
    /// invalidates on) — the same live-stream capture as [`CompletionResult`].
    Terminal { outcome: TurnOutcome, text: String },
}

/// What `send_message` should do when the agent already has a turn in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnBusy {
    /// Compose-bar default: append to the FIFO backlog; it dispatches when the
    /// in-flight turn (and any earlier queued turns) finish.
    Enqueue,
    /// Workflow-step default (system-design §7): refuse with `Busy` so an
    /// autonomous collision surfaces instead of silently serializing.
    FailFast,
}

/// What a caller of [`Dispatcher::send_message_with`] chooses that the compose
/// path leaves to defaults.
///
/// `message_id`: the receipt id for this send. `None` mints one (the compose
/// path). A caller that must correlate the send's events before the dispatch
/// returns chooses it: the actor can emit the send's first event before the
/// caller has the receipt back, so an observer of the event stream (the MCP
/// send ledger) registers the id first and then dispatches, with no orphan
/// map and no fallback matching.
///
/// `emit_user_message`: emit a live `user_message` for the send once it is
/// durable. `false` for the compose path, which renders its user turn
/// optimistically; `true` for a backend-originated send that has no frontend
/// optimistic turn.
///
/// `announce_accepted`: emit `send_accepted` as the actor admits the send, so
/// the window can show a send it did not make as queued, with its cancel
/// button, before the turn starts. `false` for the compose path, whose row
/// already exists, and for workflow sends, which stay as they were.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SendOptions {
    pub message_id: Option<MessageId>,
    pub emit_user_message: bool,
    pub announce_accepted: bool,
}

/// How a compaction is queued: the receipt's `message_id`, when the caller
/// registered it ahead of the actor's first event, and whether its admission
/// is announced (`NormalizedEvent::SendAccepted` with `kind: compaction`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompactOptions {
    pub message_id: Option<MessageId>,
    pub announce_accepted: bool,
}

/// Result of `send_message`. `Busy` is only possible under [`OnBusy::FailFast`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    /// The send was accepted (queued or started immediately). The `turn_id`
    /// arrives later on the correlated `TurnStart`.
    Accepted(MessageId),
    /// `FailFast` was requested and the agent was busy; nothing was enqueued.
    Busy,
}

/// Outcome of a [`Dispatcher::cancel`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CancelOutcome {
    /// A cancel was delivered to the agent's actor. The actor no-ops if no turn
    /// is live (idle or already past its terminal) — token-presence is the
    /// in-actor cancellability signal, so "delivered" does not guarantee a turn
    /// was actually running.
    Requested,
    /// No actor exists for the agent (never dispatched, or already shut down).
    NothingToCancel,
}

/// The payload of a removed queued message, returned so the UI can restore the
/// composer text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedQueuedMessage {
    pub agent_id: AgentId,
    pub send_id: SendId,
    pub prompt: String,
    /// Attachments of the removed send, returned so the compose bar can restore
    /// the chips alongside the text (consistent with restoring the prompt).
    pub attachments: Vec<Attachment>,
}

/// Why [`Dispatcher::remove_queued_message`] returned nothing. Typed so the
/// frontend doesn't fake-restore composer text for a message it cannot actually
/// take back — and split into two arms because those are two different facts
/// about the queue, and reporting the wrong one would tell a caller the item is
/// gone when it is about to run.
///
/// Deliberately **not** `#[non_exhaustive]`: it crosses no IPC boundary, and the
/// reason for splitting it is that a caller should be forced to look again when a
/// third reason appears rather than absorbing it into a wildcard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RemoveQueuedMessageError {
    /// No such queued message — already dequeued/started, already removed, never
    /// existed, or the agent has no actor.
    #[error("no queued message with that id")]
    NotQueued,
    /// The message is queued, is **still** queued, and will run: it is not a
    /// send, so there is no composer text to hand back. Today that means a
    /// compaction; see [`Dispatcher::compact_agent`] for why `cancel_send` is the
    /// way to get rid of one.
    #[error("that queued message cannot be removed")]
    NotRemovable,
}

/// Commands sent to an agent's actor over its `mpsc` channel.
enum Command {
    /// Append work (or, under `FailFast`, reject if the agent is busy). The
    /// actor — the single authority — decides; `reply` is `Some` only for
    /// `FailFast` (the `Enqueue` path already returned its `MessageId`).
    Enqueue {
        item: WorkItem,
        on_busy: OnBusy,
        reply: Option<oneshot::Sender<SendOutcome>>,
    },
    /// Remove a queued message by id; reply with its payload or why not.
    Remove {
        message_id: MessageId,
        reply: oneshot::Sender<Result<RemovedQueuedMessage, RemoveQueuedMessageError>>,
    },
    /// Await the agent's **current in-flight turn's** terminal (the per-agent
    /// forward-source wait). Replies [`CurrentTurnWait::Idle`] at once if no turn
    /// is running; otherwise the reply is held and fired with
    /// [`CurrentTurnWait::Terminal`] when the running turn reaches its terminal —
    /// the same instant the completion signal fires, since both ride the
    /// turn's terminal-synthesis points.
    WaitForCurrentTurn {
        reply: oneshot::Sender<CurrentTurnWait>,
    },
    /// **Non-blocking** peek: reply `Some(kind)` iff a turn is *actively running*
    /// right now, `None` when the agent is free. Unlike `WaitForCurrentTurn` it
    /// never holds the reply — used by completed-only forwarding to reject a
    /// still-streaming source without waiting on it, and by the fork gate.
    ///
    /// The kind rides along because "busy" alone cannot be explained to a user:
    /// a compacting agent is not "still responding," and a caller that says so is
    /// describing a turn that will never produce a reply.
    PeekCurrentTurn {
        reply: oneshot::Sender<Option<TurnKind>>,
    },
    /// Reply `true` while this actor owns running or queued work. External
    /// session handoff uses this to avoid starting a second process against a
    /// harness session Switchboard is still driving.
    PeekWorkPending { reply: oneshot::Sender<bool> },
    /// Reply `true` while this actor owns work for `send_id`: its turn running
    /// or draining after its terminal, or its item still queued. Work for
    /// another send, a compaction included, answers `false`.
    PeekSendPending {
        send_id: SendId,
        reply: oneshot::Sender<bool>,
    },
    /// Reply `true` iff an `Enqueue` under `FailFast` arriving now would be
    /// accepted — see [`Dispatcher::accepts_now`]. Answered with the same
    /// predicate the `FailFast` admission arm uses, so the two cannot drift.
    PeekAcceptsNow { reply: oneshot::Sender<bool> },
    /// Cancel the running turn (out-of-band; no-op if none is live).
    Cancel(CancelSource),
    /// Cancel a whole *send* on this agent: fire the running turn's cancel
    /// token **iff** the running item's `send_id` matches, and drop any queued
    /// items of that send. No-op otherwise (already past this send, or never
    /// had it). Out-of-band, no reply — effects surface as the turn's
    /// synthesized `Cancelled` terminal.
    CancelSend {
        send_id: SendId,
        source: CancelSource,
    },
    /// Stop the whole agent: fire the running turn's cancel token (if any) **and**
    /// clear the entire backlog, **without** shutting the actor down — the agent
    /// stays loaded and idle, ready for new work. Out-of-band, no reply; the
    /// running turn's effect surfaces as its synthesized `Cancelled` terminal, and
    /// the dropped queued items are discarded silently (never journaled, so the
    /// frontend's optimistic cleanup is the only place they need resolving — same
    /// as `CancelSend`'s queued drop, just unscoped).
    CancelAgent { source: CancelSource },
    /// Close the actor: reject further work, clear the backlog, cancel any
    /// running turn, drain it, then signal `reply` and exit.
    Shutdown {
        source: CancelSource,
        reply: oneshot::Sender<()>,
    },
}

/// Outcome of classifying a slot for [`Dispatcher::is_safe_to_fork_from`].
/// Extracted so the `Closing` arm is testable: teardown completes too quickly to
/// observe reliably through the public API, and an untested guard is one someone
/// later "simplifies" away.
enum SlotForkSafety {
    Decided(bool),
    AskActor(mpsc::UnboundedSender<Command>),
}

fn fork_safety_from_slot(slot: Option<&AgentSlot>) -> SlotForkSafety {
    match slot {
        Some(AgentSlot::Active(tx)) => SlotForkSafety::AskActor(tx.clone()),
        // Mid-teardown: the slot flips to `Closing` before cancellation and
        // subprocess drain finish, so the agent may still be writing its session
        // file. Unknowable means unsafe.
        Some(AgentSlot::Closing { .. }) => SlotForkSafety::Decided(false),
        // No actor ever existed, or it has fully exited (a removed agent's
        // has: its slot turns `Removed` only after its drain) — nothing of
        // ours is writing that session.
        None | Some(AgentSlot::Removed) => SlotForkSafety::Decided(true),
    }
}

/// The dispatcher's per-agent map slot.
///
/// `Active` holds the actor's command sender (no `busy` watch — contention is
/// decided inside the actor for `FailFast`, and teardown completion comes from
/// the `Shutdown` reply, so a watch would be dead state inviting a
/// check-then-act race).
///
/// `Closing` is the **resurrection guard**: while an agent is being torn down
/// (`shutdown_agent`), its slot is `Closing` so a racing `send_message` is
/// rejected rather than spawning a *fresh* actor that would drive the same
/// harness session concurrently with the draining turn (the double-drive the
/// project lock exists to prevent). The dispatcher upholds its own
/// one-driver-per-agent invariant here rather than relying on an app-layer
/// guard. The entry is removed only after the actor's `Shutdown` reply, so a
/// *later* send (e.g. project re-open) creates a new actor normally. Its
/// `removed` flag is set by a removal that joins another shutdown: the slot
/// then becomes `Removed` instead of clearing. The flag is never taken back,
/// because the removal that set it cannot know whether another removal still
/// counts on it; only a removal that closed the slot itself, and failed with
/// no other removal involved, leaves the agent usable.
///
/// `Removed` is permanent: the agent was deleted ([`Dispatcher::remove_agent`]),
/// so no send may start it again, whoever sent it and however late. Without
/// it, a send that found the agent's record just before the deletion would
/// start a fresh actor whose turn nothing could see or stop. Agent ids are
/// never reused, so the mark costs one map entry until the app quits.
enum AgentSlot {
    Active(mpsc::UnboundedSender<Command>),
    Closing {
        /// A removal joined this shutdown: once the actor has stopped, the slot
        /// becomes `Removed` instead of clearing, so nothing can start the
        /// agent in between. Never cleared once set.
        removed: bool,
        /// The closing actor's command sender, for questions only: the actor
        /// keeps answering while it drains its turn, and
        /// [`Dispatcher::has_work_for_send`] asks it which send that turn
        /// answers. Never used to start work. `None` when a removal found no
        /// actor.
        actor: Option<mpsc::UnboundedSender<Command>>,
    },
    Removed,
}

/// An actor told to shut down, its slot `Closing` until the caller settles it.
/// Dropped before the actor has stopped (its caller was cancelled), it waits
/// for the actor in the background and then clears the slot, so a `Closing`
/// slot never outlives its actor with nobody left to clear it: that agent
/// would refuse every send until the app restarted.
struct Closing {
    agents: Arc<Mutex<HashMap<AgentId, AgentSlot>>>,
    agent_id: AgentId,
    /// The actor's command sender, held until it stops: an actor whose channel
    /// has no sender left sees it closed while it is still finishing its turn,
    /// and the slot's copy, kept only for questions, goes when the slot is
    /// settled.
    sender: mpsc::UnboundedSender<Command>,
    /// The actor's `Shutdown` reply; `None` once received, or when the actor
    /// was already gone.
    stopped: Option<oneshot::Receiver<()>>,
}

impl Closing {
    /// Wait for the actor to stop. The slot stays `Closing` for the caller to
    /// settle.
    async fn stopped(&mut self) {
        if let Some(stopped) = self.stopped.as_mut() {
            let _ = stopped.await;
        }
        self.stopped = None;
    }
}

impl Drop for Closing {
    fn drop(&mut self) {
        let Some(stopped) = self.stopped.take() else {
            return;
        };
        let agents = Arc::clone(&self.agents);
        let agent_id = self.agent_id;
        let sender = self.sender.clone();
        let finish = async move {
            let _ = stopped.await;
            drop(sender);
            finish_closing(&agents, agent_id);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(finish);
            }
            // No runtime means nothing can send to the agent either.
            Err(_) => {
                finish_closing(&self.agents, agent_id);
            }
        }
    }
}

/// How a removal holds the agent's slot.
enum RemovalClaim {
    /// This removal closed the slot: it waits for the actor, if there was one,
    /// and settles the slot itself.
    Owner(Option<Closing>),
    /// Another shutdown holds the slot (flagged for removal now), or the agent
    /// is already removed.
    Joined,
}

/// Settle a `Closing` slot once its actor has stopped: cleared, so a later
/// send starts a fresh actor, or `Removed` when a removal deleted the agent
/// meanwhile. Return whether the slot was cleared for reuse.
fn finish_closing(agents: &Mutex<HashMap<AgentId, AgentSlot>>, agent_id: AgentId) -> bool {
    let mut agents = lock(agents);
    match agents.get(&agent_id) {
        Some(AgentSlot::Closing { removed: true, .. }) => {
            agents.insert(agent_id, AgentSlot::Removed);
            false
        }
        Some(AgentSlot::Closing { removed: false, .. }) => {
            agents.remove(&agent_id);
            true
        }
        _ => false,
    }
}

/// Errors returned by the conversation-journal write contract. See
/// [`ConversationJournal`].
#[derive(Debug, thiserror::Error)]
#[error("conversation journal write failed: {0}")]
pub struct JournalError(pub Box<dyn std::error::Error + Send + Sync + 'static>);

/// A sink for outbound events. The dispatcher emits one event per
/// `NormalizedEvent` on the channel `agent:<agent_id>` — the same channel for
/// the lifetime of the agent (per-agent, not per-turn).
pub trait EventEmitter: Send + Sync {
    fn emit(&self, name: &str, payload: serde_json::Value);
}

/// Test double — records emissions for assertion, and offers an async wait so
/// tests can deterministically block until the agent's event stream reaches a
/// state (e.g. `AgentIdle` observed) without a per-send join handle.
#[derive(Default)]
pub struct RecordingEmitter {
    events: Mutex<Vec<(String, serde_json::Value)>>,
    notify: Notify,
}

impl RecordingEmitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of all emissions since construction.
    pub fn snapshot(&self) -> Vec<(String, serde_json::Value)> {
        lock(&self.events).clone()
    }

    pub fn len(&self) -> usize {
        lock(&self.events).len()
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.events).is_empty()
    }

    /// Resolve once a recorded event satisfies `pred`. Uses the
    /// register-before-recheck pattern so an `emit` racing between the check
    /// and the await is not lost.
    pub async fn wait_for(&self, mut pred: impl FnMut(&[(String, serde_json::Value)]) -> bool) {
        loop {
            let fut = self.notify.notified();
            tokio::pin!(fut);
            fut.as_mut().enable();
            if pred(&lock(&self.events)) {
                return;
            }
            fut.await;
        }
    }

    /// Convenience: resolve once an event of the given `type` tag for `agent_id`
    /// (or any agent, if the event is turn-scoped) has been recorded. Matches on
    /// the wire `type` field; counts occurrences ≥ `count`.
    pub async fn wait_for_type(&self, event_type: &str, count: usize) {
        self.wait_for(|events| {
            events
                .iter()
                .filter(|(_, v)| v["type"] == event_type)
                .count()
                >= count
        })
        .await;
    }
}

impl EventEmitter for RecordingEmitter {
    fn emit(&self, name: &str, payload: serde_json::Value) {
        lock(&self.events).push((name.to_owned(), payload));
        self.notify.notify_waiters();
    }
}

/// Switchboard's user-side conversation persistence, injected like
/// [`EventEmitter`] so the dispatcher stays app-agnostic. The dispatcher (via
/// the actor) owns the *timing*; the app-side implementation owns the *path*
/// (which project's `journal.jsonl`) and the `send_id`; core owns the *format*.
///
/// This refines the "Switchboard stores no transcript" invariant: Switchboard
/// owns the user-send journal + non-completed-turn outcomes; harness session
/// files own completed-turn agent content. The two partition cleanly.
///
/// **The two methods have deliberately different failure contracts:**
///
/// - `record_send` is **fail-closed**: written *before* the turn's subprocess
///   is spawned, returns `Result`. If it fails, the actor does **not** start
///   the turn and surfaces a `MessageFailed` (the async analogue of the
///   pre-actor synchronous fail-closed `Err`). The unified transcript sources
///   the user's messages from the journal, so a silently-lost send record would
///   become an assistant reply with no user message above it after restart.
/// - `record_outcome` is **best-effort**: by the time it fires, the turn has
///   already run. It returns `()`; the implementation logs on failure. The
///   degradation if lost is a mislabel, not data loss.
pub trait ConversationJournal: Send + Sync {
    /// Written when a turn *starts* (immediately before dispatch), one per
    /// recipient. **Fail-closed** — `Err` aborts the turn-start.
    fn record_send(
        &self,
        turn_id: TurnId,
        agent_id: AgentId,
        prompt: &str,
        attachments: &[Attachment],
        at: DateTime<Utc>,
    ) -> Result<(), JournalError>;

    /// Written on a **non-completed** terminal (failed or cancelled) — never
    /// for a completed turn (whose content lives in the harness session file).
    /// **Best-effort.**
    fn record_outcome(
        &self,
        turn_id: TurnId,
        agent_id: AgentId,
        outcome: &TurnOutcome,
        started_at: DateTime<Utc>,
        ended_at: DateTime<Utc>,
    );

    /// Written when the turn's stable per-turn `hydration_key` first becomes
    /// known: **mid-turn** on a `TurnIdentity` event (Claude announces it at the
    /// first assistant message; the Codex adapter recovers it on the cancel
    /// path), else at the terminal from `TurnEnd.first_message_id` (Codex's
    /// normal completion). Records the durable send↔turn join so the transcript
    /// merge matches this turn to its send by key instead of by counting.
    /// Writing at first knowledge — rather than only at the terminal — shrinks
    /// the window where a mid-turn conversation re-read finds no link, and
    /// gives cancelled turns (whose partial content is on disk) a link at all.
    ///
    /// **Best-effort, like `record_outcome`** — and deliberately *not* fail-closed
    /// like `record_send`: a lost link just drops that turn to positional
    /// correlation, and a write failure must never fail the turn. Unlike the
    /// other best-effort methods it **returns whether the record persisted** —
    /// it is the only journal write with a natural second chance: an early
    /// (mid-turn) write that fails can be retried at the terminal, and marking
    /// it "written" without knowing would silently forfeit that retry. The
    /// retry exists **only on the terminal path**; a cancelled Codex turn's
    /// write (no terminal ever runs — the cancel latch owns it) is a single
    /// best-effort attempt by design. Not called for a keyless turn (no
    /// `hydration_key` ever surfaced); at most one *persisted* link per turn
    /// (the dispatcher gates the terminal write on the early one).
    fn record_link(
        &self,
        turn_id: TurnId,
        agent_id: AgentId,
        hydration_key: &str,
        at: DateTime<Utc>,
    ) -> bool;
}

/// Sink for **stream-only** (class-C) metadata that has no harness-side
/// on-disk equivalent, so Switchboard persists it to survive an app restart.
/// Parallel to [`ConversationJournal`]: the dispatcher owns *when* a snapshot
/// is recorded (on a `RateLimitEvent` whose `source` is `StreamOnly`); the
/// app-side impl owns *where* (the per-agent metadata sidecar).
///
/// **Best-effort, not load-bearing.** Returns `()`; the implementation logs
/// and swallows write errors. The cache is a UX improvement (restart
/// continuity), not a correctness dependency — a failed write degrades to
/// "the agent bar is empty until the next event," exactly the pre-cache
/// behavior, never a failed turn.
pub trait MetadataCache: Send + Sync {
    /// Persist the latest rate-limit snapshot for `agent_id`. Last-write-wins.
    fn record_rate_limit(
        &self,
        agent_id: AgentId,
        info: serde_json::Value,
        model: Option<String>,
        captured_at: DateTime<Utc>,
    );

    /// Persist the latest context-window size and its source-message join key
    /// for `agent_id`. Last-write-wins.
    /// Stream-only for Claude (the window lives in `result.modelUsage`, never
    /// in the session file), so it must be cached to let the context bar
    /// render on reopen instead of blanking until the next turn.
    fn record_context_window(
        &self,
        agent_id: AgentId,
        context_window: u32,
        model: String,
        message_id: String,
        captured_at: DateTime<Utc>,
    );

    /// Persist the window the latest compaction ran with, keyed by its
    /// `compact_boundary` record's `uuid` rather than a message id, which a
    /// compaction has none of. Last-write-wins. Stream-only for Claude, like
    /// the window above; the loader reattaches it to the compaction's marker
    /// so the context bar reads the compacted size over the right window after
    /// a reopen.
    fn record_compaction_window(
        &self,
        agent_id: AgentId,
        context_window: u32,
        model: String,
        boundary_id: String,
        captured_at: DateTime<Utc>,
    );

    /// Persist the latest environment-inventory snapshot for `agent_id`.
    /// Last-write-wins. Stream-only for Claude (`system/init` carries the
    /// registries, the session file records none of them), so it must be
    /// cached for the card to show what the last turn loaded rather than
    /// falling back to the status-less config registries after a restart.
    fn record_inventory(
        &self,
        agent_id: AgentId,
        inventory: SessionInventory,
        captured_at: DateTime<Utc>,
    );

    /// Append one real-spend turn's cost + overage telemetry, keyed on the
    /// turn's per-message id. Stream-only for Claude (cost/overage arrive on the
    /// `result` record, never in the session file), so it must be persisted to
    /// re-attach the inline cost + "using credits" marker to the right message
    /// on reopen. Unlike the snapshots above this is an append-log (one record
    /// per turn), not last-write-wins. `message_id` is the join key the
    /// hydrated turn carries; the dispatcher gates on its presence + real-spend,
    /// not on harness identity.
    fn record_turn_spend(
        &self,
        agent_id: AgentId,
        message_id: String,
        total_cost_usd: Option<f64>,
        spend: TurnSpend,
        captured_at: DateTime<Utc>,
    );
}

/// No-op metadata cache for tests and any caller that doesn't persist
/// stream-only metadata (e.g. the live end-to-end harness).
pub struct NoopMetadataCache;

impl MetadataCache for NoopMetadataCache {
    fn record_rate_limit(
        &self,
        _: AgentId,
        _: serde_json::Value,
        _: Option<String>,
        _: DateTime<Utc>,
    ) {
    }
    fn record_context_window(&self, _: AgentId, _: u32, _: String, _: String, _: DateTime<Utc>) {}
    fn record_compaction_window(&self, _: AgentId, _: u32, _: String, _: String, _: DateTime<Utc>) {
    }
    fn record_inventory(&self, _: AgentId, _: SessionInventory, _: DateTime<Utc>) {}
    fn record_turn_spend(
        &self,
        _: AgentId,
        _: String,
        _: Option<f64>,
        _: TurnSpend,
        _: DateTime<Utc>,
    ) {
    }
}

/// Error returned when persisting a captured session locator fails. See
/// [`SessionLocatorSink`].
#[derive(Debug, thiserror::Error)]
#[error("session locator persist failed: {0}")]
pub struct SessionLocatorError(pub Box<dyn std::error::Error + Send + Sync + 'static>);

/// Sink for a runtime-captured [`SessionLocator`], injected like
/// [`MetadataCache`]/[`ConversationJournal`] so the dispatcher stays
/// app-agnostic. The dispatcher calls this on an
/// [`AdapterEvent::SessionLocatorCaptured`] (emitted when a Codex/Antigravity
/// adapter first learns — or, on an Antigravity fork-and-heal, re-learns — its
/// locator); the app-side impl persists it to the agent's registry record.
///
/// **Load-bearing, unlike `MetadataCache`.** A persist failure means the next
/// turn would start a fresh session and silently drop context, so the
/// dispatcher fails the turn (synthesizes a `Failed { AdapterFailure }` terminal
/// and tears the child down via the turn's cancel token), matching the old
/// sidecar-write-failure semantics. The metadata cache, by contrast, swallows
/// write errors.
pub trait SessionLocatorSink: Send + Sync {
    /// Persist `locator` as `agent_id`'s session identity. Returns `Err` only on
    /// a genuine persistence failure (registry write / lookup error).
    fn persist(
        &self,
        agent_id: AgentId,
        locator: SessionLocator,
    ) -> Result<(), SessionLocatorError>;
}

/// No-op locator sink for tests and callers with no registry (e.g. the live
/// end-to-end harness, which dispatches against the real CLI without persisting
/// the locator). Always succeeds, so a capture event never fails the turn.
pub struct NoopSessionLocatorSink;

impl SessionLocatorSink for NoopSessionLocatorSink {
    fn persist(&self, _: AgentId, _: SessionLocator) -> Result<(), SessionLocatorError> {
        Ok(())
    }
}

/// No-op journal for tests and any caller that doesn't persist the user side.
pub struct NoopJournal;

impl ConversationJournal for NoopJournal {
    fn record_send(
        &self,
        _: TurnId,
        _: AgentId,
        _: &str,
        _: &[Attachment],
        _: DateTime<Utc>,
    ) -> Result<(), JournalError> {
        Ok(())
    }
    fn record_outcome(
        &self,
        _: TurnId,
        _: AgentId,
        _: &TurnOutcome,
        _: DateTime<Utc>,
        _: DateTime<Utc>,
    ) {
    }
    // "Persisted" by definition — a noop journal has nothing to retry into,
    // so reporting `false` would only trigger pointless terminal re-attempts.
    fn record_link(&self, _: TurnId, _: AgentId, _: &str, _: DateTime<Utc>) -> bool {
        true
    }
}

/// Everything needed to run one turn, produced fresh by a
/// [`DispatchContextFactory`] at the moment a turn starts.
///
/// `adapter` and `cwd` are stable for an agent's lifetime. **`agent` is not** —
/// it is re-read from the app's live registry cache on every `build`, precisely
/// because a session locator captured mid-turn by the locator sink has to reach
/// the *next* turn's dispatch input. An earlier version of this doc listed it as
/// immutable, which is what made it look harmless for `preflight` to sample it a
/// second time; it now receives the record built here instead. `emitter`,
/// `options`, and `journal` are likewise rebuilt per dispatch so per-dispatch
/// state is never frozen at enqueue.
pub struct DispatchContext {
    pub adapter: Arc<dyn HarnessAdapter>,
    pub cwd: PathBuf,
    pub agent: AgentRecord,
    pub emitter: Arc<dyn EventEmitter>,
    pub options: DispatchOptions,
    pub journal: Arc<dyn ConversationJournal>,
    pub metadata: Arc<dyn MetadataCache>,
    pub locator_sink: Arc<dyn SessionLocatorSink>,
}

/// Why [`DispatchContextFactory::preflight`] refused to start a turn.
///
/// `message` is what the user reads on the failed send. `kind` is set only for
/// a cause a program should act on differently from a generic failure, and
/// rides out on the `MessageFailed` event; `None` for every other refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightRefusal {
    pub message: String,
    pub kind: Option<MessageFailureKind>,
}

impl PreflightRefusal {
    /// A refusal with no typed cause.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: None,
        }
    }

    #[must_use]
    pub fn with_kind(mut self, kind: MessageFailureKind) -> Self {
        self.kind = Some(kind);
        self
    }
}

/// What a turn must keep alive for its whole lifetime, handed back by
/// [`DispatchContextFactory::preflight`] and bound by the turn loop until the
/// turn ends.
///
/// **Deliberately concrete, not an opaque `Box<dyn Send>`.** The permit's whole
/// meaning is "handles whose closing ends this turn's claim," and naming the
/// handles is what makes releasing legible in the one type whose job is to make
/// releasing automatic. Revisit if a permit ever has to carry something that is
/// not a handle — the project-scoped admission claim recorded as a precondition
/// of the directory-repair affordance is the case that would force it.
///
/// **The dispatcher never looks inside it.** It holds `File` handles because the
/// only thing a turn currently needs to own is an advisory lock on the harness
/// session file(s) it will write, and an advisory lock *is* an open handle —
/// releasing it means closing the file, which `Drop` already does. Binding the
/// permit locally in the turn loop therefore releases on every terminal,
/// cancellation, drain, shutdown, and panic path without the dispatcher knowing
/// what release means or a single explicit release call existing to be missed.
///
/// The alternative — a `pending_guard` slot on the factory that `build` fills
/// and someone later clears — puts the same obligation back on call-site
/// discipline, which is the failure mode this shape exists to remove.
#[derive(Debug, Default)]
pub struct TurnPermit {
    /// Held, never read: dropping these handles is the entire behaviour. The
    /// leading underscore is what states that to the compiler and the reader.
    _held: Vec<std::fs::File>,
}

impl TurnPermit {
    /// A permit that owns nothing — the factory had no session to lock (no
    /// locator captured yet), or has no locking policy at all.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// A permit owning `held` until the turn ends.
    #[must_use]
    pub fn holding(held: Vec<std::fs::File>) -> Self {
        Self { _held: held }
    }
}

/// Builds a [`DispatchContext`] for an agent's next turn. Injected by the app
/// (like [`EventEmitter`] / [`ConversationJournal`]) and **owned by the agent's
/// actor** for its lifetime — the actor calls `build` at the moment each turn
/// starts, so any per-dispatch state it reads (e.g. `needs_session_meta`) is
/// current, never frozen at enqueue. `send_id` is the only per-message input;
/// the prompt rides on the work item separately.
///
/// The app impl must capture only agent-lifetime-stable data plus live `Arc`
/// handles — never `Arc<Dispatcher>` — so there is no reference cycle: the
/// dispatcher owns each actor's command sender, that sender is what keeps the
/// actor parked rather than exiting, and the actor owns this factory. A
/// **`Weak<Dispatcher>`** is fine and is what `preflight` uses to ask whether
/// another agent is mid-turn; upgrade failure means teardown, and the policy
/// decides what to do about that.
pub trait DispatchContextFactory: Send + Sync {
    fn build(&self, send_id: SendId) -> DispatchContext;

    /// Model/effort intent captured when a send is submitted. This is called
    /// before the work item enters the actor queue, including when the actor
    /// already exists and ignores the newly supplied factory for context
    /// construction. Factories with no selection semantics return `None`
    /// explicitly so adding a factory requires acknowledging this contract.
    fn selection_snapshot(&self) -> Option<SelectionSnapshot>;

    /// Policy check run at the moment this turn actually **starts**, before the
    /// send is journaled or any subprocess spawns. `Err(reason)` refuses just
    /// this turn; the backlog advances and later items are checked on their own
    /// terms.
    ///
    /// **Why a start-moment hook rather than a check at the command boundary.**
    /// Callers gate before enqueuing, but a send to a busy agent *queues* — so
    /// by the time it runs, the world it was checked against may be gone. The
    /// dispatcher is the only component that knows when a queued turn becomes a
    /// real one. It stays policy-free itself: the rule lives in the injected
    /// factory, and the default is "always allowed," so a factory with no
    /// start-time policy is unaffected.
    ///
    /// **Takes the `agent` from the already-built [`DispatchContext`].** The
    /// factory could read the registry cache itself — it did — but then `build`
    /// and `preflight` sample it independently, and the turn can end up holding a
    /// lock on one session while dispatching another. Whatever this authorizes
    /// has to be what actually runs, so the caller hands it over rather than the
    /// callee looking it up again.
    ///
    /// **Returns a [`TurnPermit`], so admission and acquisition are one step.**
    /// A factory that must hold something for the turn's duration — an advisory
    /// lock on the harness session file it is about to write — cannot express
    /// that by acquiring elsewhere: `build()` runs *before* this and destructures
    /// its result field-by-field, so a guard placed there would drop immediately,
    /// and a check here followed by an acquisition anywhere else is a TOCTOU
    /// hole. Handing the guard back from the same call that grants admission
    /// makes "allowed" and "holding what the permission depends on" the same
    /// fact. A factory with nothing to hold returns [`TurnPermit::none`].
    fn preflight<'a>(
        &'a self,
        agent: &'a AgentRecord,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TurnPermit, PreflightRefusal>> + Send + 'a>,
    > {
        let _ = agent;
        Box::pin(async { Ok(TurnPermit::none()) })
    }

    /// The plain per-agent event sink, used to emit `AgentIdle` after the
    /// backlog drains — at which point no per-turn context is in hand.
    /// `AgentIdle` carries no session metadata, so the per-dispatch emitter
    /// wrapping is irrelevant; returning the base emitter is sufficient.
    fn idle_emitter(&self) -> Arc<dyn EventEmitter>;
}

/// The single chokepoint for sending turns to agents. Globally keyed by
/// `AgentId` (UUID v7, globally unique), so no project context is needed here.
/// Holds only the per-agent command-channel senders; all per-agent mutable
/// state lives inside each agent's actor task.
pub struct Dispatcher {
    /// Shared with an abandoned shutdown's background cleanup ([`Closing`]).
    agents: Arc<Mutex<HashMap<AgentId, AgentSlot>>>,
}

impl Dispatcher {
    pub fn new() -> Self {
        Self {
            agents: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Number of live agent slots — `Active` actors plus any mid-teardown
    /// `Closing` slots. Zero means no actor (and therefore no harness
    /// subprocess) is being kept alive. Used to assert that teardown leaves no
    /// orphan actor. A removed agent's mark holds no actor and is not counted.
    #[must_use]
    pub fn agent_slot_count(&self) -> usize {
        lock(&self.agents)
            .values()
            .filter(|slot| !matches!(slot, AgentSlot::Removed))
            .count()
    }

    /// Accept a send for `agent_id`, spawning the agent's actor on first use.
    /// Returns `SendOutcome::Accepted(message_id)` immediately for the
    /// `Enqueue` (compose-bar) path; under `FailFast` it awaits the actor's
    /// authoritative `Accepted`/`Busy` decision. The `factory` is used only
    /// when the actor is first created (it owns the builder thereafter); later
    /// sends to an existing actor ignore the passed factory.
    ///
    /// This is the compose-bar path: it carries **no** completion handle, so no
    /// caller is awaiting the turn's terminal here. (Per-turn text is still
    /// captured always-on for current-turn waiters — see the `captured_text`
    /// declaration in the actor loop.)
    pub async fn send_message(
        &self,
        agent_id: AgentId,
        prompt: &str,
        attachments: Vec<Attachment>,
        send_id: SendId,
        factory: Arc<dyn DispatchContextFactory>,
        on_busy: OnBusy,
    ) -> SendOutcome {
        self.send_message_with(
            agent_id,
            prompt,
            attachments,
            send_id,
            factory,
            on_busy,
            SendOptions::default(),
        )
        .await
    }

    /// [`send_message`](Self::send_message) with the caller choosing what the
    /// compose path leaves to defaults — see [`SendOptions`]. The compose path
    /// keeps calling `send_message`, so its behaviour is unchanged by
    /// construction.
    // The compose path's six arguments plus the options struct; folding the
    // dispatch identity into the struct would make the struct carry what every
    // caller must supply anyway.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_message_with(
        &self,
        agent_id: AgentId,
        prompt: &str,
        attachments: Vec<Attachment>,
        send_id: SendId,
        factory: Arc<dyn DispatchContextFactory>,
        on_busy: OnBusy,
        options: SendOptions,
    ) -> SendOutcome {
        let selection = factory.selection_snapshot();
        let item = WorkItem {
            message_id: options.message_id.unwrap_or_else(Uuid::now_v7),
            send_id,
            payload: WorkPayload::Send {
                prompt: prompt.to_owned(),
                attachments,
                emit_user_message: options.emit_user_message,
                announce_accepted: options.announce_accepted,
            },
            selection,
            completion: None,
        };
        self.accept(agent_id, item, factory, on_busy).await
    }

    /// Whether a send to `agent_id` would be accepted **right now** under
    /// [`OnBusy::FailFast`] — the same rule the actor applies when it admits
    /// one: true with no actor, true when idle with an empty backlog, true when
    /// the running turn has reached its terminal and nothing is queued (the
    /// post-terminal drain accept), false otherwise and for a closing agent.
    ///
    /// Exists beside [`Self::has_pending_work`] because that one answers true
    /// for the whole turn including its post-terminal drain, so an up-front
    /// check built on it would refuse sends the dispatcher would accept, such
    /// as an immediate follow-up after the turn's terminal was observed. This
    /// is an observation, not a reservation: another caller can occupy the
    /// agent between the answer and the send, which then returns `Busy`.
    pub async fn accepts_now(&self, agent_id: AgentId) -> bool {
        let commands = {
            let agents = lock(&self.agents);
            match agents.get(&agent_id) {
                Some(AgentSlot::Active(tx)) => tx.clone(),
                Some(AgentSlot::Closing { .. } | AgentSlot::Removed) => return false,
                None => return true,
            }
        };
        let (tx, rx) = oneshot::channel();
        if commands
            .send(Command::PeekAcceptsNow { reply: tx })
            .is_err()
        {
            // The actor is gone between the lock and the send; a fresh actor
            // would be spawned for the send, so it would be accepted.
            return true;
        }
        rx.await.unwrap_or(false)
    }

    /// Accept a **manual context compaction** for `agent_id`: ask the harness to
    /// summarize its own conversation so far and continue from the summary.
    /// Spawns the agent's actor on first use and returns the receipt
    /// `MessageId`; the `turn_id` arrives later on the correlated `TurnStart`,
    /// exactly as for a send.
    ///
    /// **Always enqueues**, so there is no `OnBusy` choice and no `Busy` outcome
    /// to branch on: a compaction has no deadline and nothing awaiting it, so
    /// refusing one for contention would only ask the user to try again later.
    /// That is also why this goes straight to [`Self::enqueue`] rather than
    /// through the `OnBusy`-shaped acceptance path — a caller with no choice
    /// should not be handed an outcome whose refusing arm it cannot reach.
    /// It runs through the same actor as a send — same FIFO position, same
    /// cancellation, liveness, and terminal handling — but as
    /// [`TurnKind::Compaction`] it journals nothing, emits no user message, and
    /// produces no forwardable text. There is deliberately no awaitable variant.
    ///
    /// The caller supplies `send_id` so it can cancel the compaction through
    /// [`Self::cancel_send`] while it is still queued, before any `TurnStart`
    /// has carried that id back.
    ///
    /// Callers must gate on `HarnessKind::supports_manual_compaction` first — an
    /// adapter that cannot be driven to compact refuses at dispatch, which
    /// surfaces here as a `MessageFailed` rather than as a refusal the caller
    /// can act on.
    pub fn compact_agent(
        &self,
        agent_id: AgentId,
        send_id: SendId,
        factory: &Arc<dyn DispatchContextFactory>,
    ) -> MessageId {
        self.compact_agent_with(agent_id, send_id, factory, CompactOptions::default())
    }

    /// [`Self::compact_agent`] with the receipt's `message_id` chosen by the
    /// caller and the admission announced, for a compaction another client
    /// asked for; the `send_message_with` pattern.
    pub fn compact_agent_with(
        &self,
        agent_id: AgentId,
        send_id: SendId,
        factory: &Arc<dyn DispatchContextFactory>,
        options: CompactOptions,
    ) -> MessageId {
        // Snapshotted like a send's: the compaction must run under the model the
        // user had selected when they asked for it, not whatever is selected by
        // the time the backlog reaches it.
        let selection = factory.selection_snapshot();
        let item = WorkItem {
            message_id: options.message_id.unwrap_or_else(Uuid::now_v7),
            send_id,
            payload: WorkPayload::Compact {
                announce_accepted: options.announce_accepted,
            },
            selection,
            completion: None,
        };
        self.enqueue(agent_id, item, factory)
    }

    /// Accept a **context breakdown** for `agent_id`: ask the harness what is
    /// occupying its context window. Every property of
    /// [`Self::compact_agent`] holds here — always enqueues, runs through the
    /// same actor in the same FIFO position, journals nothing, produces no
    /// forwardable text, has no awaitable variant, and cancels through
    /// [`Self::cancel_send`] by `send_id` while queued.
    ///
    /// It goes through the actor **even though it changes nothing**, because it
    /// still writes three records to the harness's session file: the only writer
    /// of that file must stay the per-agent actor, or a report interleaves with
    /// a turn under the session lock.
    ///
    /// Callers must gate on `HarnessKind::supports_context_report` first.
    pub fn context_report_agent(
        &self,
        agent_id: AgentId,
        send_id: SendId,
        factory: &Arc<dyn DispatchContextFactory>,
    ) -> MessageId {
        // Snapshotted for the same reason a compaction's is: the report measures
        // the window of the model that will run, so it must carry the selection
        // the user had when they asked.
        let selection = factory.selection_snapshot();
        let item = WorkItem {
            message_id: Uuid::now_v7(),
            send_id,
            payload: WorkPayload::ContextReport,
            selection,
            completion: None,
        };
        self.enqueue(agent_id, item, factory)
    }

    /// Like [`send_message`](Self::send_message), but hands back a one-shot
    /// channel that resolves with the turn's [`CompletionResult`] (outcome +
    /// captured text) when this send's turn terminates. Used by the workflow
    /// runtime and the cross-agent forward resolver, which must *await* a
    /// specific send. The completion handle is delivered only on the `Accepted`
    /// arm — a `Busy` outcome means no turn started, so there is nothing to await.
    ///
    /// **Fail-fast only, by construction.** This path is always `OnBusy::FailFast`
    /// — it never enqueues. That is both the spec's rule (a workflow step *fails
    /// fast* on contention rather than queuing — system-design §7) and what makes
    /// the completion contract airtight: a `FailFast`-accepted send is dispatched
    /// by the actor as its very next action (an idle agent pops it before
    /// servicing any other command; a busy agent returns `Busy` and enqueues
    /// nothing), so an awaited item can never sit in the backlog to be queue-
    /// dropped. The handle therefore resolves with a `CompletionResult` for every
    /// accepted send; the only way it resolves `Err` is the caller dropping its
    /// own receiver. (An awaitable *enqueue* variant would re-introduce the
    /// queue-drop path — if a future milestone needs it, it must teach the queue-
    /// drop paths to fire the completion first.)
    pub async fn send_message_awaiting_completion(
        &self,
        agent_id: AgentId,
        prompt: &str,
        attachments: Vec<Attachment>,
        send_id: SendId,
        factory: Arc<dyn DispatchContextFactory>,
    ) -> AwaitableSendOutcome {
        self.send_awaitable(
            agent_id,
            prompt,
            attachments,
            send_id,
            factory,
            SendOptions::default(),
        )
        .await
    }

    /// Like [`send_message_awaiting_completion`](Self::send_message_awaiting_completion),
    /// but also emits a live [`NormalizedEvent::UserMessage`] for this send once it
    /// is durable. Used by **backend-originated workflow sends**, which have no
    /// frontend optimistic user turn: the workflow's dispatched message must still
    /// appear as a user message live (and group a fan-out into columns), exactly
    /// as it does after a reload from the journal. Emitting at the journal boundary
    /// (in the actor, after `record_send` succeeds) keeps live == reload by
    /// construction — a send whose journal write fails shows no live user message.
    ///
    /// `message_id` is the caller's, for the same reason as
    /// [`SendOptions::message_id`]: the app registers it with the send ledger
    /// before dispatching, so the turn's first event finds the entry.
    pub async fn send_workflow_message_awaiting_completion(
        &self,
        agent_id: AgentId,
        prompt: &str,
        attachments: Vec<Attachment>,
        send_id: SendId,
        message_id: MessageId,
        factory: Arc<dyn DispatchContextFactory>,
    ) -> AwaitableSendOutcome {
        self.send_awaitable(
            agent_id,
            prompt,
            attachments,
            send_id,
            factory,
            SendOptions {
                message_id: Some(message_id),
                emit_user_message: true,
                announce_accepted: false,
            },
        )
        .await
    }

    async fn send_awaitable(
        &self,
        agent_id: AgentId,
        prompt: &str,
        attachments: Vec<Attachment>,
        send_id: SendId,
        factory: Arc<dyn DispatchContextFactory>,
        options: SendOptions,
    ) -> AwaitableSendOutcome {
        let (completion_tx, completion_rx) = oneshot::channel();
        let selection = factory.selection_snapshot();
        let item = WorkItem {
            message_id: options.message_id.unwrap_or_else(Uuid::now_v7),
            send_id,
            payload: WorkPayload::Send {
                prompt: prompt.to_owned(),
                attachments,
                emit_user_message: options.emit_user_message,
                announce_accepted: options.announce_accepted,
            },
            selection,
            completion: Some(completion_tx),
        };
        match self.accept(agent_id, item, factory, OnBusy::FailFast).await {
            SendOutcome::Accepted(message_id) => AwaitableSendOutcome::Accepted {
                message_id,
                completion: completion_rx,
            },
            // `completion_rx` is dropped here — Busy means no turn, no signal.
            SendOutcome::Busy => AwaitableSendOutcome::Busy,
        }
    }

    /// Shared acceptance path for both send entry points. Spawns the actor on
    /// first use, then routes the prebuilt [`WorkItem`] through the
    /// `Enqueue`/`FailFast` decision. The item's `completion` sender (if any)
    /// rides along untouched; a path that drops the item without starting a turn
    /// drops the sender, which the awaiter observes as a failed `recv`.
    async fn accept(
        &self,
        agent_id: AgentId,
        item: WorkItem,
        factory: Arc<dyn DispatchContextFactory>,
        on_busy: OnBusy,
    ) -> SendOutcome {
        match on_busy {
            OnBusy::Enqueue => SendOutcome::Accepted(self.enqueue(agent_id, item, &factory)),
            OnBusy::FailFast => {
                // Refused ⇒ the agent is `Closing` (mid-teardown) or `Removed`:
                // reject rather than resurrect it with a fresh actor. Fail-fast
                // must not falsely report acceptance, so the rejection is just
                // `Busy` — nothing was enqueued, and there is no optimistic UI
                // bubble waiting on an event (this path has a caller awaiting a
                // `SendOutcome` instead).
                let Ok(commands) = self.ensure_actor(agent_id, factory) else {
                    return SendOutcome::Busy;
                };
                let (tx, rx) = oneshot::channel();
                if commands
                    .send(Command::Enqueue {
                        item,
                        on_busy,
                        reply: Some(tx),
                    })
                    .is_err()
                {
                    // Actor gone between the map lookup and the send.
                    return SendOutcome::Busy;
                }
                rx.await.unwrap_or(SendOutcome::Busy)
            }
        }
    }

    /// The **always-accepts** admission path, shared by the compose-bar send and
    /// by [`Self::compact_agent`]. Returns the receipt `message_id` directly
    /// rather than a `SendOutcome`, because there is no outcome to branch on:
    /// every way this can go wrong is reported to the frontend as a
    /// `MessageFailed` on the agent's event channel, and the caller still holds a
    /// real receipt for the row it already rendered.
    ///
    /// Two such failures exist, and both emit that event rather than being
    /// swallowed: the agent is `Closing` (mid-teardown — rejected rather than
    /// resurrected with a fresh actor, which would drive the same harness session
    /// concurrently with the draining turn), or the actor task is gone while a
    /// stale handle lingered. A silently-dropped item would leave its optimistic
    /// bubble spinning forever.
    fn enqueue(
        &self,
        agent_id: AgentId,
        item: WorkItem,
        factory: &Arc<dyn DispatchContextFactory>,
    ) -> MessageId {
        let message_id = item.message_id;
        let send_id = item.send_id;
        // Taken before the item moves into the channel: an announced item that
        // the actor refuses is still announced, so the window holds the entry
        // its failure resolves against instead of guessing at another.
        let announcement = announcement_of(&item);
        let failure = match self.ensure_actor(agent_id, Arc::clone(factory)) {
            Err(reason) => Some(reason),
            Ok(commands) => commands
                .send(Command::Enqueue {
                    item,
                    on_busy: OnBusy::Enqueue,
                    reply: None,
                })
                .is_err()
                .then_some("agent worker is unavailable"),
        };
        if let Some(reason) = failure {
            let emitter = factory.idle_emitter();
            let channel = channel_name(agent_id);
            if let Some(announcement) = announcement {
                emit_announcement(
                    emitter.as_ref(),
                    &channel,
                    agent_id,
                    message_id,
                    send_id,
                    announcement,
                );
            }
            emit_message_failed(
                emitter.as_ref(),
                &channel,
                message_id,
                // Pre-`record_send`: the actor never ran it, so there is no
                // durable record for a reload to reconstruct.
                None,
                agent_id,
                reason,
                None,
            );
        }
        message_id
    }

    /// Request cancellation of `agent_id`'s in-flight turn, stamping `source`.
    /// Delivered to the actor, which no-ops if no turn is live (idle or already
    /// past its terminal). `NothingToCancel` only when the agent has no actor.
    pub fn cancel(&self, agent_id: AgentId, source: CancelSource) -> CancelOutcome {
        let agents = lock(&self.agents);
        match agents.get(&agent_id) {
            Some(AgentSlot::Active(tx)) if tx.send(Command::Cancel(source)).is_ok() => {
                CancelOutcome::Requested
            }
            _ => CancelOutcome::NothingToCancel,
        }
    }

    /// Cancel a whole send across its `recipients` (system-design §7 "Cancel a
    /// send"). Delivers a send-scoped command to each recipient's actor; each
    /// actor — the single authority over its own running turn + backlog —
    /// cancels its in-flight turn **iff** that turn belongs to `send_id` and
    /// drops any still-queued item of the send, never touching a *later,
    /// unrelated* turn (the TOCTOU a frontend per-agent `cancel_turn` loop
    /// would hit). Fire-and-forget: per-recipient effects arrive as that turn's
    /// synthesized `Cancelled` terminal on the event stream; there is no
    /// aggregate send outcome.
    pub fn cancel_send(&self, send_id: SendId, recipients: &[AgentId], source: CancelSource) {
        let agents = lock(&self.agents);
        for &agent_id in recipients {
            if let Some(AgentSlot::Active(tx)) = agents.get(&agent_id) {
                let _ = tx.send(Command::CancelSend { send_id, source });
            }
        }
    }

    /// Stop an agent: cancel its in-flight turn (if any) **and** drop its entire
    /// queued backlog, leaving the actor alive and idle. Fire-and-forget — the
    /// running turn's effect arrives as its synthesized `Cancelled` terminal, and
    /// dropped queued items are discarded silently (never journaled). `NothingToCancel`
    /// only when the agent has no actor.
    pub fn cancel_agent(&self, agent_id: AgentId, source: CancelSource) -> CancelOutcome {
        let agents = lock(&self.agents);
        match agents.get(&agent_id) {
            Some(AgentSlot::Active(tx)) if tx.send(Command::CancelAgent { source }).is_ok() => {
                CancelOutcome::Requested
            }
            _ => CancelOutcome::NothingToCancel,
        }
    }

    /// Remove a not-yet-dispatched queued message by id, returning its payload
    /// so the UI can restore the composer text. **Race-safe** (the actor is the
    /// single authority): if the id is no longer enqueued — already
    /// dequeued/started, removed, or the agent has no actor — returns
    /// `Err(NotQueued)`. A queued item that is not a send — a compaction — is
    /// reported `NotRemovable` instead, and is left in the queue: this call
    /// exists to give the user's text back to the composer, and there is none.
    pub async fn remove_queued_message(
        &self,
        agent_id: AgentId,
        message_id: MessageId,
    ) -> Result<RemovedQueuedMessage, RemoveQueuedMessageError> {
        let commands = {
            let agents = lock(&self.agents);
            match agents.get(&agent_id) {
                Some(AgentSlot::Active(tx)) => tx.clone(),
                // No actor, or shutting down — nothing to remove.
                _ => return Err(RemoveQueuedMessageError::NotQueued),
            }
        };
        let (tx, rx) = oneshot::channel();
        if commands
            .send(Command::Remove {
                message_id,
                reply: tx,
            })
            .is_err()
        {
            return Err(RemoveQueuedMessageError::NotQueued);
        }
        rx.await.unwrap_or(Err(RemoveQueuedMessageError::NotQueued))
    }

    /// Await `agent_id`'s **current in-flight turn** reaching a terminal state —
    /// the per-agent forward-source wait. Resolves [`CurrentTurnWait::Idle`]
    /// immediately when the agent has no actor (never dispatched) or is idle /
    /// between queued turns; otherwise resolves [`CurrentTurnWait::Terminal`]
    /// with the running turn's outcome when it terminates.
    ///
    /// Unlike [`send_message_awaiting_completion`](Self::send_message_awaiting_completion)
    /// this awaits a turn the caller did **not** dispatch (so there is no
    /// completion handle to it), yet still returns the turn's captured text on
    /// `Terminal { Completed }` — the actor captures every turn's text from its
    /// start, so a mid-turn waiter gets the whole output without a disk read. A
    /// lost actor (`Err` on `recv`) is treated as `Idle`.
    ///
    /// **Binding semantics:** resolves for whichever turn is current when the
    /// actor *processes* this request, not when it was sent. An agent with a
    /// queued backlog can therefore bind to a later turn if its visible turn ends
    /// in the window before the actor services the request — a narrow edge
    /// accepted for v1 (forwarding the agent's next reply, not the intended one;
    /// no data loss). Pinning the exact turn would require threading the intended
    /// `turn_id` from the caller, which has no handle to thread.
    pub async fn wait_for_current_turn(&self, agent_id: AgentId) -> CurrentTurnWait {
        let commands = {
            let agents = lock(&self.agents);
            match agents.get(&agent_id) {
                Some(AgentSlot::Active(tx)) => tx.clone(),
                // No actor (never dispatched) or shutting down: no in-flight turn.
                _ => return CurrentTurnWait::Idle,
            }
        };
        let (tx, rx) = oneshot::channel();
        if commands
            .send(Command::WaitForCurrentTurn { reply: tx })
            .is_err()
        {
            return CurrentTurnWait::Idle;
        }
        rx.await.unwrap_or(CurrentTurnWait::Idle)
    }

    /// Whether an agent is safe to *fork from* right now — a stricter question
    /// than [`Self::running_turn_kind`], which reports a shutting-down agent as
    /// not running. See [`fork_safety_from_slot`] for the slot-state half of this
    /// decision.
    ///
    /// That answer is right for completed-only forwarding (nothing more will
    /// arrive) and wrong here: a slot flips to `Closing` before cancellation and
    /// subprocess drain finish, so the agent can still be writing its session
    /// file. Copying it then produces exactly the synthesized
    /// `"No response requested."` branch the fork gate exists to prevent. Only a
    /// definitely-idle agent, or one with no actor at all, is safe.
    pub async fn is_safe_to_fork_from(&self, agent_id: AgentId) -> bool {
        let commands = {
            let agents = lock(&self.agents);
            match fork_safety_from_slot(agents.get(&agent_id)) {
                SlotForkSafety::Decided(safe) => return safe,
                SlotForkSafety::AskActor(tx) => tx,
            }
        };
        let (tx, rx) = oneshot::channel();
        if commands
            .send(Command::PeekCurrentTurn { reply: tx })
            .is_err()
        {
            // The actor is gone between the lock and the send; same as `None`.
            return true;
        }
        match rx.await {
            Ok(running) => running.is_none(),
            // The actor dropped the reply — it is tearing down. Unsafe.
            Err(_) => false,
        }
    }

    /// What `agent_id` is running right now, or `None` if it is free —
    /// non-blocking: the actor answers immediately (it never holds the reply for
    /// a running turn), so completed-only forwarding can reject a still-busy
    /// source without waiting on it. `None` for an idle / never-dispatched /
    /// shutting-down agent.
    ///
    /// Reports the *kind* rather than a bare "busy" so a caller can say what the
    /// agent is doing: a [`TurnKind::Compaction`] is never going to produce a
    /// reply, so telling the user to "wait for it to finish responding" would be
    /// wrong. See [`Self::is_safe_to_fork_from`] for the stricter question that
    /// also accounts for a shutting-down agent.
    pub async fn running_turn_kind(&self, agent_id: AgentId) -> Option<TurnKind> {
        let commands = {
            let agents = lock(&self.agents);
            match agents.get(&agent_id) {
                Some(AgentSlot::Active(tx)) => tx.clone(),
                _ => return None,
            }
        };
        let (tx, rx) = oneshot::channel();
        if commands
            .send(Command::PeekCurrentTurn { reply: tx })
            .is_err()
        {
            return None;
        }
        rx.await.unwrap_or(None)
    }

    /// Whether Switchboard still owns any running or queued work for this
    /// agent. Unlike [`Self::running_turn_kind`], this stays true through
    /// post-terminal enrichment and a queued backlog, which are both unsafe
    /// moments to hand the same harness session to an external terminal.
    pub async fn has_pending_work(&self, agent_id: AgentId) -> bool {
        let commands = {
            let agents = lock(&self.agents);
            match agents.get(&agent_id) {
                Some(AgentSlot::Active(tx)) => tx.clone(),
                Some(AgentSlot::Closing { .. }) => return true,
                None | Some(AgentSlot::Removed) => return false,
            }
        };
        let (tx, rx) = oneshot::channel();
        if commands
            .send(Command::PeekWorkPending { reply: tx })
            .is_err()
        {
            // The actor is disappearing between the lock and send. Treat this
            // as busy: teardown can still be draining the harness process.
            return true;
        }
        rx.await.unwrap_or(true)
    }

    /// Whether any agent has work: [`Self::has_pending_work`] over every slot
    /// this dispatcher holds, so an agent missing from the app's own maps
    /// counts too. A closing slot counts, because its actor may still be
    /// draining a harness process. Every actor is asked before any answer is
    /// awaited, and an actor answers once a turn it is starting is running, so
    /// a turn running, starting, or queued when this is called makes it true
    /// unless the turn has ended by the time its actor answers.
    pub async fn has_any_pending_work(&self) -> bool {
        let actors: Vec<mpsc::UnboundedSender<Command>> = {
            let agents = lock(&self.agents);
            let mut actors = Vec::with_capacity(agents.len());
            for slot in agents.values() {
                match slot {
                    AgentSlot::Active(tx) => actors.push(tx.clone()),
                    AgentSlot::Closing { .. } => return true,
                    AgentSlot::Removed => {}
                }
            }
            actors
        };
        let mut replies = Vec::with_capacity(actors.len());
        for actor in actors {
            let (tx, rx) = oneshot::channel();
            if actor.send(Command::PeekWorkPending { reply: tx }).is_err() {
                // Gone between the lock and the send: as in `has_pending_work`,
                // its teardown may still be draining the harness process.
                return true;
            }
            replies.push(rx);
        }
        for reply in replies {
            if reply.await.unwrap_or(true) {
                return true;
            }
        }
        false
    }

    /// Whether this agent's actor still owns work for `send_id`: the send's
    /// turn running, or draining after its terminal until the harness's stream
    /// ends, or its item queued. Unlike [`Self::has_pending_work`], work for
    /// another send (a compaction, a `/context` report, the next message)
    /// answers `false`, during a teardown too: a closing actor still answers
    /// for the turn it drains. The actor answers no command while it starts a
    /// turn, so a call made then returns once the turn is running.
    ///
    /// No actor, or one gone before it answers, owns no work: `false`. This
    /// never starts an actor.
    pub async fn has_work_for_send(&self, agent_id: AgentId, send_id: SendId) -> bool {
        let commands = {
            let agents = lock(&self.agents);
            match agents.get(&agent_id) {
                Some(
                    AgentSlot::Active(tx)
                    | AgentSlot::Closing {
                        actor: Some(tx), ..
                    },
                ) => tx.clone(),
                Some(AgentSlot::Closing { actor: None, .. } | AgentSlot::Removed) | None => {
                    return false;
                }
            }
        };
        let (tx, rx) = oneshot::channel();
        if commands
            .send(Command::PeekSendPending { send_id, reply: tx })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    /// Close `agent_id`'s actor atomically: mark the slot `Closing` (so a racing
    /// send is rejected, not resurrected with a fresh actor), tell the actor to
    /// abandon its backlog + cancel any running turn + drain, await its reply,
    /// then drop the slot. The teardown primitive —
    /// `drain_agents_then_release_locks` calls this per agent before releasing
    /// project locks, so a lock is never released while a turn is still driving
    /// the harness session, and no *fresh* turn starts mid-teardown. Dropping
    /// the slot only after the reply lets a *later* send (e.g. project re-open)
    /// create a new actor normally.
    ///
    /// Cancel-safe: dropped before the actor stops, the slot is still cleared
    /// once it has (see [`Closing`]).
    pub async fn shutdown_agent(&self, agent_id: AgentId, source: CancelSource) {
        self.shutdown_agent_for_reuse(agent_id, source).await;
    }

    /// Shut down as [`Self::shutdown_agent`] does. Return `true` only if this
    /// call stopped an actor and cleared its slot so a later send can recreate it.
    pub async fn shutdown_agent_for_reuse(&self, agent_id: AgentId, source: CancelSource) -> bool {
        // No actor, or already `Closing` (a concurrent shutdown owns the drain
        // and the clearing) or `Removed` — nothing for this call to do.
        let Some(mut closing) = self.begin_close(agent_id, source) else {
            return false;
        };
        closing.stopped().await;
        // Actor has stopped — drop the `Closing` slot so the agent can be
        // re-created by a later send (or mark it removed, if a removal deleted
        // it meanwhile).
        finish_closing(&self.agents, agent_id)
    }

    /// Remove `agent_id` for good: shut its actor down as
    /// [`Self::shutdown_agent`] does (its running turn cancelled, its backlog
    /// dropped), then run `deregister`, which deletes the agent's record and
    /// returns whether the record is gone, with its own result. Gone, the slot
    /// becomes `Removed` and no later send can start the agent again; still
    /// there (the deletion failed), the agent works as before.
    ///
    /// The slot is `Closing` from before the shutdown until it is settled, and
    /// `deregister` runs with no await after the actor stops, so no send can
    /// start a fresh actor between the shutdown and the deletion. With no actor
    /// at all, the slot is held `Closing` for the deletion the same way. When
    /// another shutdown already holds the slot, this removal flags it, so the
    /// slot turns `Removed` rather than clearing when that shutdown's actor
    /// stops, and runs `deregister` at once.
    ///
    /// A failed deletion never takes a flag back: another removal joined to
    /// the same slot may still be deleting, and reopening the agent under it
    /// would let a send start an actor whose record then disappears. So the
    /// agent is left usable only when this removal closed the slot itself and
    /// no other removal joined it; when every removal of an overlap fails, it
    /// refuses sends until the app restarts.
    ///
    /// Cancelled while the actor stops, `deregister` never runs and the slot
    /// is cleared once the actor has stopped, leaving the agent in place.
    pub async fn remove_agent<T>(
        &self,
        agent_id: AgentId,
        source: CancelSource,
        deregister: impl FnOnce() -> (bool, T),
    ) -> T {
        let owner = match self.claim_for_removal(agent_id, source) {
            RemovalClaim::Owner(mut closing) => {
                if let Some(closing) = closing.as_mut() {
                    closing.stopped().await;
                }
                true
            }
            RemovalClaim::Joined => false,
        };
        let (gone, value) = deregister();
        let mut agents = lock(&self.agents);
        match (gone, owner) {
            (true, true) => {
                agents.insert(agent_id, AgentSlot::Removed);
            }
            // The other shutdown turns the slot `Removed` when it finishes. A
            // failure leaves the flag this removal set: see above.
            (_, false) => {}
            // Cleared, unless another removal joined and flagged it meanwhile.
            (false, true) => {
                drop(agents);
                finish_closing(&self.agents, agent_id);
            }
        }
        value
    }

    /// Take the slot for a removal in one step: an actor is told to shut down
    /// and no actor is held `Closing`, both owned by this removal; a slot
    /// another shutdown holds is flagged for removal instead.
    fn claim_for_removal(&self, agent_id: AgentId, source: CancelSource) -> RemovalClaim {
        let sender = {
            let mut agents = lock(&self.agents);
            let actor = match agents.get_mut(&agent_id) {
                Some(AgentSlot::Closing { removed, .. }) => {
                    *removed = true;
                    return RemovalClaim::Joined;
                }
                Some(AgentSlot::Removed) => return RemovalClaim::Joined,
                Some(AgentSlot::Active(tx)) => Some(tx.clone()),
                None => None,
            };
            agents.insert(
                agent_id,
                AgentSlot::Closing {
                    removed: false,
                    actor: actor.clone(),
                },
            );
            match actor {
                Some(tx) => tx,
                None => return RemovalClaim::Owner(None),
            }
        };
        RemovalClaim::Owner(Some(self.shut_down(agent_id, sender, source)))
    }

    /// Mark an `Active` slot `Closing` and tell its actor to shut down; `None`
    /// when there is no actor, or it is already closing or removed.
    fn begin_close(&self, agent_id: AgentId, source: CancelSource) -> Option<Closing> {
        let sender = {
            let mut agents = lock(&self.agents);
            match agents.get_mut(&agent_id) {
                Some(slot) => {
                    let AgentSlot::Active(tx) = slot else {
                        return None;
                    };
                    let tx = tx.clone();
                    *slot = AgentSlot::Closing {
                        removed: false,
                        actor: Some(tx.clone()),
                    };
                    tx
                }
                None => return None,
            }
        };
        Some(self.shut_down(agent_id, sender, source))
    }

    /// Tell an actor whose slot is now `Closing` to shut down.
    fn shut_down(
        &self,
        agent_id: AgentId,
        sender: mpsc::UnboundedSender<Command>,
        source: CancelSource,
    ) -> Closing {
        let (tx, rx) = oneshot::channel();
        let stopped = sender
            .send(Command::Shutdown { source, reply: tx })
            .is_ok()
            .then_some(rx);
        Closing {
            agents: Arc::clone(&self.agents),
            agent_id,
            sender,
            stopped,
        }
    }

    /// Get the command sender for an agent's actor, spawning it on first use.
    /// Refuses, with the reason, an agent that is `Closing` (mid-teardown) or
    /// `Removed`: the caller must reject the send rather than resurrect it.
    fn ensure_actor(
        &self,
        agent_id: AgentId,
        factory: Arc<dyn DispatchContextFactory>,
    ) -> Result<mpsc::UnboundedSender<Command>, &'static str> {
        let mut agents = lock(&self.agents);
        match agents.get(&agent_id) {
            Some(AgentSlot::Active(tx)) => Ok(tx.clone()),
            Some(AgentSlot::Closing { .. }) => Err("agent is shutting down"),
            Some(AgentSlot::Removed) => Err("agent was removed"),
            None => {
                let (tx, rx) = mpsc::unbounded_channel();
                agents.insert(agent_id, AgentSlot::Active(tx.clone()));
                tokio::spawn(agent_actor(agent_id, factory, rx));
                Ok(tx)
            }
        }
    }
}

impl Default for Dispatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Command {
    /// Whether the command only reads the actor's state.
    fn is_query(&self) -> bool {
        match self {
            Self::WaitForCurrentTurn { .. }
            | Self::PeekCurrentTurn { .. }
            | Self::PeekWorkPending { .. }
            | Self::PeekSendPending { .. }
            | Self::PeekAcceptsNow { .. } => true,
            Self::Enqueue { .. }
            | Self::Remove { .. }
            | Self::Cancel(_)
            | Self::CancelSend { .. }
            | Self::CancelAgent { .. }
            | Self::Shutdown { .. } => false,
        }
    }
}

/// One agent's actor: the sole owner of its backlog, running-turn cancel state,
/// and dispatch-context builder. Parks on `recv` when idle; drains its backlog
/// one turn at a time; emits `AgentIdle` when the backlog empties, unless all
/// it handled since parking were queries.
async fn agent_actor(
    agent_id: AgentId,
    factory: Arc<dyn DispatchContextFactory>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) {
    let channel = channel_name(agent_id);
    let idle_emitter = factory.idle_emitter();
    let mut backlog: VecDeque<WorkItem> = VecDeque::new();
    'main: loop {
        // Idle: park until a command arrives (or all senders drop → exit).
        let Some(cmd) = commands.recv().await else {
            break 'main;
        };
        // A query changes nothing, so answering one must not announce idle:
        // a listener that queries on `AgentIdle` would otherwise never stop.
        let mut announce_idle = !cmd.is_query();
        if let IdleAfter::Shutdown(reply) =
            apply_idle_command(cmd, agent_id, &mut backlog, idle_emitter.as_ref(), &channel)
        {
            abandon_backlog(&mut backlog, idle_emitter.as_ref(), &channel, agent_id);
            let _ = reply.send(());
            break 'main;
        }
        // Busy: drain the backlog one turn at a time. New work / removals /
        // cancels arriving *mid-turn* are handled inside `run_turn` via
        // `select!`. Between turns, absorb every already-delivered command
        // non-blockingly *before* starting the next queued message, and before
        // deciding the agent is idle. A turn stops reading commands once its
        // stream ends, and a starting turn reads none until its message has
        // reached the harness, so a cancel or removal of the next queued
        // message that arrived as the previous turn ended is honoured here or
        // not at all. A message enqueued while the prior turn was finishing
        // chains deterministically, with no `AgentIdle` flickering out between
        // the two turns.
        'busy: loop {
            loop {
                match commands.try_recv() {
                    Ok(cmd) => {
                        announce_idle |= !cmd.is_query();
                        if let IdleAfter::Shutdown(reply) = apply_between_turns_command(
                            cmd,
                            agent_id,
                            &mut backlog,
                            idle_emitter.as_ref(),
                            &channel,
                        ) {
                            abandon_backlog(
                                &mut backlog,
                                idle_emitter.as_ref(),
                                &channel,
                                agent_id,
                            );
                            let _ = reply.send(());
                            break 'main;
                        }
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    // All senders dropped → process exit.
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        backlog.clear();
                        break 'main;
                    }
                }
            }
            // Backlog empty and no command waiting → genuinely idle.
            let Some(item) = backlog.pop_front() else {
                break 'busy;
            };
            match run_turn(
                agent_id,
                &channel,
                &factory,
                item,
                &mut commands,
                &mut backlog,
            )
            .await
            {
                TurnAfter::Continue => {}
                TurnAfter::Shutdown(reply) => {
                    abandon_backlog(&mut backlog, idle_emitter.as_ref(), &channel, agent_id);
                    let _ = reply.send(());
                    break 'main;
                }
                TurnAfter::ChannelClosed => {
                    // Process exit (all senders dropped mid-turn). No
                    // frontend to notify — just abandon and stop.
                    backlog.clear();
                    break 'main;
                }
            }
        }
        if announce_idle {
            emit_event(
                idle_emitter.as_ref(),
                &channel,
                &NormalizedEvent::AgentIdle { agent_id },
                agent_id,
            );
        }
    }
}

/// Emit a `MessageFailed` for every still-queued message and clear the backlog —
/// used when an agent is torn down (`Shutdown`) so a queued-but-unstarted
/// message doesn't leave its optimistic UI bubble spinning forever. (These
/// messages are in-memory and abandoned on teardown by design; this just makes
/// the abandonment visible rather than silent.)
fn abandon_backlog(
    backlog: &mut VecDeque<WorkItem>,
    emitter: &dyn EventEmitter,
    channel: &str,
    agent_id: AgentId,
) {
    for mut item in backlog.drain(..) {
        resolve_dropped_completion(
            &mut item,
            TurnOutcome::Cancelled {
                source: CancelSource::Shutdown,
            },
        );
        emit_message_failed(
            emitter,
            channel,
            item.message_id,
            // A never-run (dropped) item — no durable record.
            None,
            agent_id,
            "agent is shutting down",
            None,
        );
    }
}

/// What the actor's *idle* command handler decided.
enum IdleAfter {
    Continue,
    Shutdown(oneshot::Sender<()>),
}

/// Handle a command received between two turns, before the next queued
/// message starts: as while idle, except that a `FailFast` send is refused
/// while work is still queued, as it is while a turn runs. The agent is not
/// free until its queue is empty.
fn apply_between_turns_command(
    cmd: Command,
    agent_id: AgentId,
    backlog: &mut VecDeque<WorkItem>,
    emitter: &dyn EventEmitter,
    channel: &str,
) -> IdleAfter {
    match cmd {
        Command::Enqueue {
            on_busy: OnBusy::FailFast,
            reply,
            ..
        } if !backlog.is_empty() => {
            if let Some(reply) = reply {
                let _ = reply.send(SendOutcome::Busy);
            }
            IdleAfter::Continue
        }
        cmd => apply_idle_command(cmd, agent_id, backlog, emitter, channel),
    }
}

/// Handle a command received while no turn is running.
fn apply_idle_command(
    cmd: Command,
    agent_id: AgentId,
    backlog: &mut VecDeque<WorkItem>,
    emitter: &dyn EventEmitter,
    channel: &str,
) -> IdleAfter {
    match cmd {
        Command::Enqueue {
            item,
            on_busy: _,
            reply,
        } => {
            // Idle, or between turns with nothing queued (a queued backlog
            // refuses FailFast in `apply_between_turns_command`) ⇒ nothing is
            // running or waiting, so FailFast is satisfiable: accept.
            let message_id = item.message_id;
            admit(backlog, item, emitter, channel, agent_id);
            if let Some(reply) = reply {
                let _ = reply.send(SendOutcome::Accepted(message_id));
            }
            IdleAfter::Continue
        }
        Command::Remove { message_id, reply } => {
            let _ = reply.send(remove_from_backlog(backlog, agent_id, message_id));
            IdleAfter::Continue
        }
        // No turn live (idle, or between queued turns) ⇒ nothing to wait on; the
        // source's latest completed output, if any, is already on disk.
        Command::WaitForCurrentTurn { reply } => {
            let _ = reply.send(CurrentTurnWait::Idle);
            IdleAfter::Continue
        }
        // No turn live ⇒ not running.
        Command::PeekCurrentTurn { reply } => {
            let _ = reply.send(None);
            IdleAfter::Continue
        }
        Command::PeekWorkPending { reply } => {
            let _ = reply.send(!backlog.is_empty());
            IdleAfter::Continue
        }
        Command::PeekSendPending { send_id, reply } => {
            let _ = reply.send(backlog.iter().any(|item| item.send_id == send_id));
            IdleAfter::Continue
        }
        // Idle ⇒ a FailFast send is accepted (the backlog is empty whenever the
        // actor parks; a non-empty one here is the instant before it drains).
        Command::PeekAcceptsNow { reply } => {
            let _ = reply.send(backlog.is_empty());
            IdleAfter::Continue
        }
        // No turn live ⇒ cancel is a no-op.
        Command::Cancel(_) => IdleAfter::Continue,
        // No turn live ⇒ only this send's *queued* items can exist; drop them
        // and emit MessageCancelled for each.
        Command::CancelSend { send_id, source } => {
            drop_queued_send(backlog, send_id, source, emitter, channel, agent_id);
            IdleAfter::Continue
        }
        // No turn live ⇒ drop the whole backlog (the actor stays alive),
        // emitting MessageCancelled for each dropped send.
        Command::CancelAgent { source } => {
            drop_all_queued(backlog, source, emitter, channel, agent_id);
            IdleAfter::Continue
        }
        // The caller (`agent_actor`) abandons the backlog (emitting
        // `MessageFailed` for each queued message) before replying.
        Command::Shutdown { source: _, reply } => IdleAfter::Shutdown(reply),
    }
}

/// What `run_turn` decided after the turn settled.
enum TurnAfter {
    /// Keep draining the backlog (turn completed/failed/cancelled normally).
    Continue,
    /// A `Shutdown` was received mid-turn; the turn was cancelled and drained.
    /// The actor should abandon the backlog, reply, and exit.
    Shutdown(oneshot::Sender<()>),
    /// All command senders dropped mid-turn (process exit). The turn was
    /// cancelled and drained; the actor should stop with no reply target.
    ChannelClosed,
}

/// Run one turn to completion, multiplexing the adapter event stream against
/// incoming commands. Builds the dispatch context (reading per-dispatch state
/// live), journals the send fail-closed, dispatches, emits `TurnStart`, then
/// drains — handling `Cancel`/`Enqueue`/`Remove`/`Shutdown` promptly via
/// `select!`.
// A single linear turn lifecycle (build → journal → user-message → dispatch →
// emit → drain); splitting it would scatter the fail-closed ordering it must
// keep in one place.
#[allow(clippy::too_many_lines)]
async fn run_turn(
    agent_id: AgentId,
    channel: &str,
    factory: &Arc<dyn DispatchContextFactory>,
    item: WorkItem,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    backlog: &mut VecDeque<WorkItem>,
) -> TurnAfter {
    let mut context = factory.build(item.send_id);
    if let Some(selection) = &item.selection {
        context.agent.model.clone_from(&selection.model);
        context.agent.effort.clone_from(&selection.effort);
    }
    let DispatchContext {
        adapter,
        cwd,
        agent,
        emitter,
        mut options,
        journal,
        metadata,
        locator_sink,
    } = context;
    // Take the completion sender out of the item so the failure paths below can
    // fire it on early return; on success it is handed to `drain_turn`, which
    // fires it at the turn's terminal. Partial move — the remaining `item`
    // fields stay accessible.
    let mut completion = item.completion;
    let kind = item.payload.kind();
    let turn_id: TurnId = Uuid::now_v7();
    let started_at = Utc::now();

    // Wait, briefly, for the harness PATH to be resolved from the user's login
    // shell. A GUI launch inherits a PATH too minimal to find the CLIs, and the
    // real one is captured asynchronously — so an agent spawned inside that
    // window would run its *entire* turn against a best-guess PATH. Detection
    // gets a corrective re-probe; a running child does not. Awaited, not
    // blocked on, so this never occupies a runtime worker.
    if path_readiness().await == switchboard_harness::subprocess::PathSource::Capturing {
        tracing::warn!(
            %agent_id,
            %turn_id,
            "dispatching before the login-shell PATH resolved; the agent will use the \
             fallback PATH for this turn"
        );
    }

    // Start-moment admission, ahead of the journal write: a refused turn must
    // leave no durable trace, exactly like the journal-failure path below. This
    // is the **freshest** judgement available — the caller's pre-enqueue check
    // answered a question that may have gone stale while this item sat in the
    // backlog — and it is deliberately sited after the PATH wait above so no
    // unrelated await separates it from the dispatch it gates. It is also where
    // the turn takes ownership of whatever it must hold while it runs, which is
    // why it hands back a permit rather than a bare `Ok`.
    // Bound, not discarded: the permit owns whatever this turn must hold until it
    // ends (today, the session-file locks). `_permit` keeps it alive to the end
    // of `run_turn`, which is `drain_turn`'s return — a bare `_` would drop it
    // here and release the locks before the subprocess ever spawned.
    //
    // **And `drain_turn` returns only once the event stream is exhausted, on
    // every path.** Its sole stream-side exit is `maybe_event == None`; cancel
    // and shutdown fire the token and keep draining rather than returning early.
    // So the permit outlives the subprocess even when the turn is cancelled or
    // the actor is being torn down. That is the assumption that makes a
    // turn-scoped lock correct rather than merely well-intentioned — if anyone
    // ever makes the drain loop return before the stream ends, this stops
    // holding and the lock has to move with it.
    //
    // `agent` is the record `build` produced, not a fresh read — see
    // [`DispatchContextFactory::preflight`].
    let _permit = match factory.preflight(&agent).await {
        Ok(permit) => permit,
        Err(refusal) => {
            let reason = refusal.message;
            emit_message_failed(
                emitter.as_ref(),
                channel,
                item.message_id,
                // Nothing was journaled, so reload has no send to reconstruct.
                None,
                agent_id,
                &reason,
                refusal.kind,
            );
            fire_completion(
                &mut completion,
                TurnOutcome::Failed {
                    // `AdapterFailure` is wrong here — nothing reached an
                    // adapter, this is a policy refusal — and it matches the
                    // journal-failure path below, which is equally wrong.
                    // **The rule: a policy refusal must not be classified as an
                    // adapter failure.** Honouring it means giving `MessageFailed`
                    // a cause (it carries none, so the frontend hardcodes
                    // `adapter_failure`) and branching on it in the reducer —
                    // a wire change, so it is not made here. It is not cosmetic:
                    // this path fires during ordinary Fork use, so a documented
                    // product behaviour's only machine-readable signal currently
                    // says the CLI crashed, and no differentiated retry UI can be
                    // built until it stops.
                    kind: FailureKind::AdapterFailure,
                    message: reason,
                },
                String::new(),
            );
            return TurnAfter::Continue;
        }
    };

    let token = CancellationToken::new();
    options.cancel_token = token.clone();

    // The one place a send and a compaction diverge before the stream exists:
    // what gets written down, what the user is shown, and which adapter
    // operation runs. A compaction reaches none of the first two — the journal
    // is the **user's** side of the conversation (system-design §3) and a
    // compaction is not something the user said, so there is no send to make
    // durable and no user message to render.
    let launched = match &item.payload {
        WorkPayload::Send {
            prompt,
            attachments,
            emit_user_message: announce_user_message,
            announce_accepted: _,
        } => {
            // Clean prompt is journaled (below) and queued; the agent-facing
            // footer of `label: <absolute path>` lines is appended only here, at
            // the dispatch boundary, so adapters stay attachment-unaware. Empty
            // attachments → the prompt is returned unchanged.
            let dispatch_prompt = render_prompt_with_attachments(prompt, attachments);

            // A message too large for the CLI's argument list is refused here,
            // ahead of the journal: journaling first would make a message that
            // can never be sent durable, and reload would show it (and its
            // failure) on every open. Nothing is journaled, so no send_id.
            // Measured on the text the CLI receives, footer included.
            if let Err(e) = check_prompt_size(&dispatch_prompt) {
                let message = e.to_string();
                emit_message_failed(
                    emitter.as_ref(),
                    channel,
                    item.message_id,
                    None,
                    agent_id,
                    &message,
                    None,
                );
                fire_completion(
                    &mut completion,
                    TurnOutcome::Failed {
                        kind: FailureKind::AdapterFailure,
                        message,
                    },
                    String::new(),
                );
                return TurnAfter::Continue;
            }

            // Fail-closed: journal the send before spawning. On failure, no turn
            // starts, no outcome marker (the journal is what's broken — a marker
            // would orphan), and we surface MessageFailed. Advance the backlog
            // regardless.
            if let Err(e) = journal.record_send(turn_id, agent_id, prompt, attachments, started_at)
            {
                emit_message_failed(
                    emitter.as_ref(),
                    channel,
                    item.message_id,
                    // The journal write itself failed — there is no durable send for reload
                    // to reconstruct, so the frontend must not invent a row.
                    None,
                    agent_id,
                    &e.to_string(),
                    None,
                );
                // An awaited send must not hang because its turn never started.
                fire_completion(
                    &mut completion,
                    TurnOutcome::Failed {
                        kind: FailureKind::AdapterFailure,
                        message: e.to_string(),
                    },
                    String::new(),
                );
                return TurnAfter::Continue;
            }

            // The send is now durable (journaled above). For a backend-originated send (a
            // workflow `send`, which has no frontend optimistic user turn), surface its
            // message as a live user message before the turn starts — so the live view
            // matches the reloaded journal view. Emitting *past* `record_send` means a
            // journal-write failure (handled above) shows no live user message either.
            if *announce_user_message {
                emit_user_message(
                    emitter.as_ref(),
                    channel,
                    item.send_id,
                    prompt,
                    attachments,
                    started_at,
                    agent_id,
                );
            }

            adapter
                .dispatch(&agent, &cwd, &dispatch_prompt, turn_id, options)
                .await
        }
        // A distinct adapter operation, not `dispatch` with a magic prompt: the
        // harnesses that cannot be mechanically driven to compact answer a
        // `/compact` *prompt* with a model-authored claim of success while
        // nothing is compacted, so the refusal has to live in the type of the
        // call. `options` rides through unchanged — the cancel token is what
        // makes a compaction cancellable like any other turn.
        WorkPayload::Compact { .. } => adapter.compact(&agent, &cwd, turn_id, options).await,
        // Same reasoning as the compaction above, and the same hazard: a
        // `/context` *prompt* on a harness without the local interception is
        // answered by the model with an invented breakdown, so the refusal has
        // to live in the type of the call rather than in a string.
        WorkPayload::ContextReport => adapter.context_report(&agent, &cwd, turn_id, options).await,
    };

    let stream = match launched {
        Ok(stream) => stream,
        Err(e) => {
            let message = e.to_string();
            let outcome = TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                message: message.clone(),
            };
            // A send is journaled by now but its turn never started: record a
            // Failed marker against the minted turn_id (intentional — restart
            // shows a failed turn, not an orphan user message) and carry the
            // send_id so live attaches the marker identically to reload. A
            // compaction journaled nothing and stays that way: no marker, and no
            // send_id, so the frontend invents no transcript row for it.
            let durable_send_id = match kind {
                TurnKind::Send => {
                    journal.record_outcome(turn_id, agent_id, &outcome, started_at, Utc::now());
                    Some(item.send_id)
                }
                TurnKind::Compaction | TurnKind::ContextReport => None,
            };
            emit_message_failed(
                emitter.as_ref(),
                channel,
                item.message_id,
                durable_send_id,
                agent_id,
                &message,
                None,
            );
            fire_completion(&mut completion, outcome, String::new());
            return TurnAfter::Continue;
        }
    };

    emit_event(
        emitter.as_ref(),
        channel,
        &NormalizedEvent::TurnStart {
            turn_id,
            message_id: item.message_id,
            send_id: item.send_id,
            started_at,
        },
        agent_id,
    );

    drain_turn(
        agent_id,
        channel,
        turn_id,
        kind,
        item.send_id,
        started_at,
        &emitter,
        &journal,
        &metadata,
        &locator_sink,
        &token,
        completion,
        stream,
        commands,
        backlog,
    )
    .await
}

/// Drain a single turn's event stream while multiplexing commands. Returns
/// whether the actor should keep draining its backlog or shut down.
// The command-multiplexing select! loop is one cohesive state machine; splitting
// it to satisfy the line/arg pedantic lints would scatter the cancel/enqueue/
// shutdown handling that must be read together.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn drain_turn(
    agent_id: AgentId,
    channel: &str,
    turn_id: TurnId,
    kind: TurnKind,
    running_send_id: SendId,
    started_at: DateTime<Utc>,
    emitter: &Arc<dyn EventEmitter>,
    journal: &Arc<dyn ConversationJournal>,
    metadata: &Arc<dyn MetadataCache>,
    locator_sink: &Arc<dyn SessionLocatorSink>,
    token: &CancellationToken,
    completion: Option<oneshot::Sender<CompletionResult>>,
    mut stream: EventStream,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    backlog: &mut VecDeque<WorkItem>,
) -> TurnAfter {
    // Everything that must be fired at this turn's terminal: the per-send
    // completion handle (if any) plus any per-agent current-turn waiters that
    // register mid-turn. Both fire together at every terminal-synthesis point.
    let mut awaiters = TurnAwaiters {
        completion,
        current_turn: Vec::new(),
    };
    // `Some` only while this turn is part of the user's conversation. A
    // compaction journals **nothing** — no send, no outcome marker, no send↔turn
    // link — because the journal is the user's side of the conversation
    // (system-design §3) and a compaction is not part of it: there is no message
    // for reload to reconstruct, and an outcome marker would render as a failed
    // *turn* the user never sent. Every journal write below reaches the journal
    // through this binding, so for a compaction there is simply nowhere to write.
    //
    // Belt-and-braces for the two link sites: a compaction's parser emits no
    // `TurnIdentity` and no `first_message_id`, so they cannot fire today — but a
    // parser change must not be able to journal a link for a compaction.
    let conversation_journal: Option<&dyn ConversationJournal> =
        (kind == TurnKind::Send).then(|| &**journal);
    // Current-turn waiters bound to a *compaction*, held here rather than in
    // `awaiters` — they are answered at stream drain, not at the terminal. See
    // where they are drained, below the loop.
    let mut maintenance_waiters: Vec<oneshot::Sender<CurrentTurnWait>> = Vec::new();
    let mut terminal_seen = false;
    // The terminal outcome + captured text, stashed once observed so a
    // `WaitForCurrentTurn` arriving *after* the terminal but before the stream
    // ends (the post-terminal enrichment-drain window) is answered immediately
    // with the same payload rather than registered against a turn that already
    // fired its awaiters.
    let mut terminal: Option<(TurnOutcome, String)> = None;
    let mut cancel_source: Option<CancelSource> = None;
    let mut shutdown_reply: Option<oneshot::Sender<()>> = None;
    let mut channel_closed = false;
    // Accumulated answer content for the turn — the text a forward/aggregate
    // consumer reads, delivered to both the completion handle and the
    // current-turn waiters. Captured for **every** turn from its start, not only
    // awaited ones: a current-turn waiter (manual forward) registers *mid-turn*,
    // so the prefix it would otherwise miss must already be buffered. The cost is
    // one bounded `String` per in-flight turn — negligible for a desktop app, and
    // it removes the disk-flush race the manual path would otherwise hit. What
    // counts as answer content lives in `TextCapture`, beside the disk read it
    // must match byte-for-byte.
    let mut captured_text = TextCapture::default();
    // Diagnostic-only record of whether the adapter produced anything the
    // transcript can render. A completed turn without content or tool activity
    // may be valid for a future harness shape, so it remains Completed; the
    // warning simply turns a silent parser regression into an actionable log.
    let mut visible_output_seen = false;
    // The hydration key this turn's durable send↔turn link was **persisted**
    // with, set only when `record_link` reports success — a swallowed write
    // failure must not forfeit the terminal retry. Carrying the key (not a
    // bool) also lets the terminal detect an early/terminal disagreement,
    // which today is contractually impossible (both come from one adapter
    // field) but must be loud, not silent, if an adapter ever regresses.
    let mut recorded_link_key: Option<String> = None;
    // Set when the dispatcher itself synthesizes a `Failed` terminal (a
    // load-bearing locator-persist failure). Distinct from the cancel latch:
    // cancellation deliberately still forwards buffered content (system-design
    // §7) and a normal terminal still forwards Codex post-terminal enrichment —
    // but a force-failed turn is authoritatively over, so **every** subsequent
    // adapter event is dropped (the adapter may still be mid-stream, e.g.
    // Antigravity's post-exit drain emits content + `SessionMeta` after the
    // capture). We keep looping only to service commands and let the child exit.
    let mut force_failed = false;
    // A rate-limit payload and the model that names its model-specific window
    // arrive as separate events. Keep their same-turn association here so the
    // metadata sidecar can restore the exact label after restart. Either event
    // may arrive first (compaction currently emits rate limit before init), so
    // a later model observation repairs the just-written snapshot.
    //
    // The payload's **own capture time** is held beside it, because that repair
    // rewrites the row and must not restamp it: the snapshot's `captured_at` is
    // what orders one agent's restored reading against another's, and a model
    // label is not a new measurement. Restamping let a stale reading outrank a
    // fresher one from a sibling agent and told the user it was measured just
    // now.
    let mut rate_limit_model: Option<String> = None;
    let mut stream_rate_limit_payload: Option<serde_json::Value> = None;
    let mut stream_rate_limit_captured_at: Option<DateTime<Utc>> = None;

    loop {
        tokio::select! {
            // Bias the stream so buffered events drain promptly; commands are
            // rare. (Not required for correctness — both arms are cancel-safe.)
            biased;

            maybe_event = stream.next() => {
                let Some(event) = maybe_event else { break };
                // A force-failed turn is authoritatively over — drop every
                // further adapter event (content, meta, terminal) rather than
                // forward output for a turn the UI already saw fail.
                if force_failed {
                    continue;
                }
                // Sole-terminal contract guard: after a turn's terminal, further
                // turn-scoped events from the adapter are a contract violation
                // (the Claude multi-`result` background-agent regression shipped
                // exactly this pair — a duplicate terminal AND content after it).
                // Drop them at this boundary so the turn is over on the wire,
                // not just in the frontend reducer: a duplicate TurnEnd would
                // re-take `captured_text` as empty, re-fire waiters, and
                // overwrite the `terminal` stash that post-terminal
                // `WaitForCurrentTurn` answers from. Agent-scoped enrichment
                // (`RateLimitEvent`/`SessionMeta` — Codex and Antigravity emit
                // these post-terminal by design) and the internal locator event
                // keep flowing. The cancel path is unaffected: during the
                // post-cancel drain `terminal_seen` is still false (the
                // synthesized Cancelled comes later), so cancel's deliberate
                // buffered-content forwarding survives.
                if terminal_seen && event.is_turn_scoped() {
                    if matches!(&event, AdapterEvent::TurnEnd { .. }) {
                        tracing::warn!(
                            agent_id = %agent_id, %turn_id,
                            "duplicate TurnEnd from adapter after terminal — dropped (sole-terminal contract violation)"
                        );
                    } else {
                        tracing::debug!(
                            agent_id = %agent_id, %turn_id,
                            "turn-scoped adapter event after terminal — dropped"
                        );
                    }
                    continue;
                }
                // Accumulate the turn's answer content (see the `captured_text`
                // declaration for why this is always-on). Placed after the
                // force-failed and post-terminal drops above, so nothing that
                // arrives once the turn is over reaches a forward.
                captured_text.observe(&event);
                if matches!(
                    &event,
                    AdapterEvent::ContentChunk { .. }
                        | AdapterEvent::ToolStarted { .. }
                        | AdapterEvent::ToolCompleted { .. }
                ) {
                    visible_output_seen = true;
                }
                // Internal adapter→dispatcher event: persist the runtime-captured
                // session locator to the **running turn's** agent (never an
                // event-supplied id — see `SessionLocatorCaptured`). Load-bearing:
                // a lost locator silently starts a fresh session next turn, so a
                // persist failure fails the turn and tears the child down via the
                // cancel token. Never forwarded to the frontend.
                if let AdapterEvent::SessionLocatorCaptured { locator } = &event {
                    if let Err(e) = locator_sink.persist(agent_id, locator.clone()) {
                        if terminal_seen {
                            // Can't fail an already-terminal turn; the locator is
                            // lost but the turn outcome stands. Surface loudly.
                            tracing::error!(
                                agent_id = %agent_id, %turn_id, error = %e,
                                "session locator persist failed after the turn's terminal — locator lost"
                            );
                        } else {
                            // A force-failed turn produced no forwardable output.
                            let outcome = TurnOutcome::Failed {
                                kind: FailureKind::AdapterFailure,
                                message: format!("failed to persist session locator: {e}"),
                            };
                            synthesize_terminal(
                                emitter.as_ref(),
                                channel,
                                turn_id,
                                agent_id,
                                started_at,
                                conversation_journal,
                                &mut awaiters,
                                &outcome,
                                "",
                            );
                            terminal_seen = true;
                            terminal = Some((outcome, String::new()));
                            force_failed = true;
                            // Tear down the child; the adapter may still be
                            // mid-stream (Antigravity's post-exit drain), and
                            // `force_failed` drops anything it emits from here on.
                            token.cancel();
                        }
                    }
                    continue;
                }
                // Durable send↔turn key-join, written the moment the turn's
                // stable hydration identity is first known instead of waiting
                // for the terminal: Claude emits `TurnIdentity` at its first
                // assistant message (seconds in), and the Codex adapter emits it
                // from its cancel-path session-file read — the only chance a
                // cancelled turn gets, since the cancel latch below never lets a
                // terminal write the link. Early writing shrinks the window
                // where a mid-turn conversation re-read finds no link and must
                // fall back to text/positional correlation, and stops
                // cancellations from accumulating permanently link-less sends.
                // The event still flows to the frontend below (no `continue`).
                if let AdapterEvent::TurnIdentity { message_id, .. } = &event
                    && recorded_link_key.is_none()
                    && let Some(journal) = conversation_journal
                {
                    // Explicit statement (not a conjunct in the chain above),
                    // matching the terminal site's spelling of this same
                    // operation: whether the journal write executes must never
                    // depend on conjunct order — a lost link degrades silently
                    // to positional, with no error anywhere to notice.
                    let persisted = journal.record_link(turn_id, agent_id, message_id, Utc::now());
                    if persisted {
                        recorded_link_key = Some(message_id.clone());
                    }
                }
                if let AdapterEvent::TurnEnd {
                    outcome,
                    ended_at,
                    first_message_id,
                    ..
                } = &event
                {
                    // A duplicate terminal was already dropped by the
                    // turn-scoped guard above, so from here `terminal_seen`
                    // is false and this is the turn's first terminal.
                    //
                    // Cancellation latch: once cancel fired, the actor owns the
                    // terminal — drop a real terminal that races in afterwards
                    // so the synthesized Cancelled wins.
                    if token.is_cancelled() {
                        continue;
                    }
                    // A compaction produces no content by design (it streams no
                    // answer), so this diagnostic would fire on every successful
                    // one — it is a send-shaped expectation.
                    if kind == TurnKind::Send
                        && matches!(outcome, TurnOutcome::Completed)
                        && !visible_output_seen
                    {
                        tracing::warn!(
                            agent_id = %agent_id,
                            %turn_id,
                            "adapter completed a turn without visible content or tool activity"
                        );
                    }
                    terminal_seen = true;
                    if !matches!(outcome, TurnOutcome::Completed)
                        && let Some(journal) = conversation_journal
                    {
                        journal.record_outcome(turn_id, agent_id, outcome, started_at, *ended_at);
                    }
                    // Terminal fallback for the durable send↔turn key-join: a
                    // harness that never surfaced a mid-turn `TurnIdentity`
                    // (Codex's normal completion) carries the key here instead —
                    // and it doubles as the RETRY for an early write that failed
                    // to persist (`recorded_link_key` still `None`). Written for
                    // `Completed` AND `Failed` (a failed-with-content turn's
                    // partial output is on disk and needs the same correlation).
                    // Best-effort — a failed link write must not fail the turn;
                    // it just drops to positional. Complements the `Outcome`
                    // above: a failed-with-content turn writes both (link
                    // correlates content, outcome supplies the badge). A keyless
                    // terminal writes neither; a cancelled turn never reaches
                    // here (latch above) — its only link chance is the early
                    // `TurnIdentity` write.
                    //
                    // A terminal key DISAGREEING with the persisted early key is
                    // a contract violation (both come from one adapter field) —
                    // warn and never write the second link. The early key stays
                    // authoritative by policy: the merge's poison rule keys on
                    // `hydration_key`, so two *different* keys naming one send
                    // is NOT a detectable conflict — both links would stay live
                    // and claim-once would pick whichever turn the walk reaches
                    // first. Writing the second link converts a loud anomaly
                    // into a silent arbitrary pick; do not "simplify" this into
                    // writing both.
                    if let Some(key) = first_message_id
                        && let Some(journal) = conversation_journal
                    {
                        match &recorded_link_key {
                            None => {
                                if journal.record_link(turn_id, agent_id, key, *ended_at) {
                                    recorded_link_key = Some(key.clone());
                                }
                            }
                            Some(early) if early == key => {}
                            Some(early) => {
                                tracing::warn!(
                                    agent_id = %agent_id,
                                    %turn_id,
                                    early_key = %early,
                                    terminal_key = %key,
                                    "terminal hydration key disagrees with the persisted early link — keeping the early link, not writing a second (adapter contract violation)"
                                );
                            }
                        }
                    }
                    // Fire the awaited-send + current-turn waiters with the real
                    // outcome. Only a completed turn carries forwardable text; a
                    // failed terminal has none.
                    let text = if matches!(outcome, TurnOutcome::Completed) {
                        std::mem::take(&mut captured_text).finish()
                    } else {
                        String::new()
                    };
                    awaiters.fire(outcome, &text);
                    terminal = Some((outcome.clone(), text));
                }
                if let AdapterEvent::TurnEnd { model: Some(model), .. }
                    | AdapterEvent::SessionMeta { model, .. } = &event
                    && !model.is_empty()
                    && rate_limit_model.as_deref() != Some(model.as_str())
                {
                    rate_limit_model = Some(model.clone());
                    if let Some(payload) = &stream_rate_limit_payload {
                        metadata.record_rate_limit(
                            agent_id,
                            payload.clone(),
                            rate_limit_model.clone(),
                            // The reading's own capture time, never `now`: this
                            // write attaches a label to a measurement already
                            // taken, and the timestamp is an ordering key.
                            stream_rate_limit_captured_at.unwrap_or_else(Utc::now),
                        );
                    }
                }
                // Persist stream-only (class-C) rate-limit snapshots so they
                // survive an app restart. The gate is on the event's `source`,
                // not the harness — keeping the dispatcher harness-agnostic.
                // Session-file-backed payloads (Codex) are already durable on
                // disk and are not re-persisted. Best-effort: the cache logs
                // and swallows write errors, so this never blocks the turn.
                if let AdapterEvent::RateLimitEvent { agent_id: a, info, source } = &event
                    && *source == RateLimitSource::StreamOnly
                {
                    stream_rate_limit_payload = Some(info.clone());
                    // Arrival time, and the one place it is taken: this is the
                    // instant the reading was observed, and every later write of
                    // the same payload reuses it.
                    let captured_at = Utc::now();
                    stream_rate_limit_captured_at = Some(captured_at);
                    metadata.record_rate_limit(
                        *a,
                        info.clone(),
                        rate_limit_model.clone(),
                        captured_at,
                    );
                }
                // Persist the stream-only environment inventory, on the same
                // source-gated and harness-agnostic terms as the two snapshots
                // around it: Claude's `system/init` (class C) is cached so the
                // card can show what the last turn actually loaded, while
                // Codex's rollout-derived inventory (class B) is re-read from
                // the harness's own file on every load and must not be
                // shadow-cached.
                if let AdapterEvent::SessionMeta { agent_id: a, inventory, source, .. } = &event
                    && *source == SessionMetaSource::StreamOnly
                {
                    metadata.record_inventory(*a, inventory.clone(), Utc::now());
                }
                // Persist the stream-only context window so the context bar
                // survives restart. Same source-gated, harness-agnostic posture
                // as the rate-limit snapshot above: only `StreamOnly` (Claude's
                // `result.modelUsage`, class C) is persisted; `SessionFileBacked`
                // (Codex, class B) is already durable in the harness file and is
                // NOT shadow-cached. Keyed on the running turn's `agent_id` since
                // `TurnEnd` carries none. A cancelled terminal already `continue`d
                // above, so this only fires for a real completed/failed turn.
                if let AdapterEvent::TurnEnd {
                    usage: Some(usage),
                    context_window_source: Some(ContextWindowSource::StreamOnly { model }),
                    stable_message_id: Some(message_id),
                    ..
                } = &event
                    && let Some(context_window) = usage.context_window
                    && usage.context_tokens_after_turn.is_some_and(|occupancy| {
                        occupancy <= u64::from(context_window)
                    })
                {
                    metadata.record_context_window(
                        agent_id,
                        context_window,
                        model.clone(),
                        message_id.clone(),
                        Utc::now(),
                    );
                }
                // A completed compaction's window, keyed by its boundary record
                // rather than a message id. Same gate on a plausible occupancy;
                // a failed compaction withholds usage, so it never gets here.
                if let AdapterEvent::TurnEnd {
                    usage: Some(usage),
                    context_window_source:
                        Some(ContextWindowSource::StreamOnlyCompaction { model, boundary_id }),
                    ..
                } = &event
                    && let Some(context_window) = usage.context_window
                    && usage.context_tokens_after_turn.is_some_and(|occupancy| {
                        occupancy <= u64::from(context_window)
                    })
                {
                    metadata.record_compaction_window(
                        agent_id,
                        context_window,
                        model.clone(),
                        boundary_id.clone(),
                        Utc::now(),
                    );
                }
                // Persist the turn's stream-only cost + overage so the inline
                // cost / "using credits" marker re-attaches to the right message
                // on reopen. Gate on a join key being present AND the turn being
                // real-spend — not on harness identity (Claude is the only
                // harness that derives a key + real-spend today, so the gate is
                // self-selecting and the dispatcher stays harness-agnostic). A
                // cancelled terminal already `continue`d above, so this only
                // fires for a real completed/failed turn. Best-effort: the cache
                // logs and swallows write errors.
                if let AdapterEvent::TurnEnd {
                    usage,
                    spend: Some(spend),
                    stable_message_id: Some(message_id),
                    ..
                } = &event
                    && spend.real_spend
                {
                    metadata.record_turn_spend(
                        agent_id,
                        message_id.clone(),
                        usage.as_ref().and_then(|u| u.total_cost_usd),
                        spend.clone(),
                        Utc::now(),
                    );
                }
                // Capture events are handled above and never reach here, so this
                // always yields `Some`; the `if let` keeps the contract explicit.
                if let Some(normalized) = event.into_normalized() {
                    emit_event(emitter.as_ref(), channel, &normalized, agent_id);
                }
            }

            // Disabled once closed: a closed channel answers `None` at once on
            // every poll, so leaving it enabled spins this loop at full CPU
            // until the turn's stream ends.
            maybe_cmd = commands.recv(), if !channel_closed => {
                match maybe_cmd {
                    None => {
                        // All senders dropped while a turn ran (process exit) —
                        // cancel and drain, then signal ChannelClosed so the
                        // actor stops (no reply target, backlog abandoned).
                        channel_closed = true;
                        if !terminal_seen && cancel_source.is_none() {
                            cancel_source = Some(CancelSource::Shutdown);
                            token.cancel();
                        }
                    }
                    Some(Command::Cancel(src)) => {
                        // Post-terminal cancel is a no-op (token-presence guard).
                        if !terminal_seen {
                            cancel_source.get_or_insert(src);
                            token.cancel();
                        }
                    }
                    Some(Command::Enqueue { item, on_busy, reply }) => {
                        match on_busy {
                            OnBusy::FailFast => {
                                // FailFast normally refuses while a turn runs. But once
                                // our own turn has reached terminal and we're only
                                // draining post-terminal enrichment events with nothing
                                // else queued, the agent is effectively free — accept and
                                // let the new turn start when drain finishes, rather than
                                // spuriously failing a back-to-back same-agent send
                                // (the completion signal fires at terminal, before the
                                // actor parks idle). Genuine contention — a turn still
                                // mid-flight (terminal not seen) or other work already
                                // queued — still returns Busy, preserving the
                                // workflow "contention = step failure" rule.
                                if accepts_fail_fast_mid_turn(terminal_seen, backlog) {
                                    let message_id = item.message_id;
                                    admit(backlog, item, emitter.as_ref(), channel, agent_id);
                                    if let Some(reply) = reply {
                                        let _ = reply.send(SendOutcome::Accepted(message_id));
                                    }
                                } else if let Some(reply) = reply {
                                    let _ = reply.send(SendOutcome::Busy);
                                }
                            }
                            OnBusy::Enqueue => {
                                let message_id = item.message_id;
                                admit(backlog, item, emitter.as_ref(), channel, agent_id);
                                if let Some(reply) = reply {
                                    let _ = reply.send(SendOutcome::Accepted(message_id));
                                }
                            }
                        }
                    }
                    Some(Command::Remove { message_id, reply }) => {
                        let _ = reply.send(remove_from_backlog(backlog, agent_id, message_id));
                    }
                    Some(Command::WaitForCurrentTurn { reply }) => match kind {
                        // Registered mid-compaction *or* arriving after its
                        // terminal — either way it is held and answered `Idle` at
                        // stream drain (see below the loop), never here.
                        TurnKind::Compaction | TurnKind::ContextReport => {
                            maintenance_waiters.push(reply);
                        }
                        // Mid-turn: register to fire at this turn's terminal. If
                        // the terminal already passed (we're draining post-terminal
                        // enrichment), answer immediately with the stashed outcome
                        // + text — registering would strand the caller.
                        TurnKind::Send => match &terminal {
                            Some((outcome, text)) => {
                                let _ = reply.send(CurrentTurnWait::Terminal {
                                    outcome: outcome.clone(),
                                    text: text.clone(),
                                });
                            }
                            None => awaiters.current_turn.push(reply),
                        },
                    },
                    Some(Command::PeekCurrentTurn { reply }) => {
                        // A send stops being "running" at its terminal: its output
                        // is final there, and a completed-only forward may read
                        // past it while the actor drains post-terminal enrichment.
                        // A compaction reports running for the whole drain
                        // instead — what it changed lives in the session file, and
                        // that file is settled only once the adapter has reaped
                        // the process, which is the end of the stream rather than
                        // the terminal. Same boundary its waiters resolve at.
                        let running = match kind {
                            TurnKind::Send => terminal.is_none(),
                            TurnKind::Compaction | TurnKind::ContextReport => true,
                        };
                        let _ = reply.send(running.then_some(kind));
                    }
                    // The actor still owns this turn while it drains
                    // post-terminal enrichment, and may also hold a backlog.
                    Some(Command::PeekWorkPending { reply }) => {
                        let _ = reply.send(true);
                    }
                    // This turn is the send's until the stream ends, through
                    // the post-terminal drain: a harness may still be writing
                    // the turn's record of its end then.
                    Some(Command::PeekSendPending { send_id, reply }) => {
                        let _ = reply.send(
                            running_send_id == send_id
                                || backlog.iter().any(|item| item.send_id == send_id),
                        );
                    }
                    // The same predicate as the `FailFast` enqueue arm above:
                    // free once this turn's terminal has passed and nothing is
                    // queued, busy otherwise.
                    Some(Command::PeekAcceptsNow { reply }) => {
                        let _ = reply.send(accepts_fail_fast_mid_turn(terminal_seen, backlog));
                    }
                    Some(Command::CancelSend { send_id, source }) => {
                        // Fire the running turn's cancel token only if this turn
                        // belongs to the send (post-terminal cancel is a no-op
                        // via the token-presence guard); either way drop any
                        // still-queued items of the same send. A send maps to at
                        // most one item per agent, so these are mutually
                        // exclusive in practice.
                        if running_send_id == send_id && !terminal_seen {
                            cancel_source.get_or_insert(source);
                            token.cancel();
                        }
                        drop_queued_send(backlog, send_id, source, emitter.as_ref(), channel, agent_id);
                    }
                    Some(Command::CancelAgent { source }) => {
                        // Stop the agent: cancel the running turn (post-terminal
                        // cancel no-ops via the token-presence guard) and drop the
                        // whole backlog. Unlike Shutdown, the actor keeps running —
                        // it drains this turn to its terminal then parks idle.
                        if !terminal_seen {
                            cancel_source.get_or_insert(source);
                            token.cancel();
                        }
                        drop_all_queued(backlog, source, emitter.as_ref(), channel, agent_id);
                    }
                    Some(Command::Shutdown { source, reply }) => {
                        // Cancel the running turn and keep draining to its
                        // terminal; the actor abandons the backlog (emitting
                        // MessageFailed per queued message) and replies once this
                        // returns.
                        if !terminal_seen {
                            cancel_source.get_or_insert(source);
                            token.cancel();
                        }
                        shutdown_reply = Some(reply);
                    }
                }
            }
        }
    }

    if !terminal_seen && token.is_cancelled() {
        // Adapter ended the stream on cancel without a terminal — the actor owns
        // the cancelled terminal. `cancel_source` is set whenever the token was
        // fired here, so `unwrap_or` covers only the structurally-unreachable
        // case.
        let source = cancel_source.unwrap_or(CancelSource::User);
        // A cancelled turn never completed — no forwardable output.
        synthesize_terminal(
            emitter.as_ref(),
            channel,
            turn_id,
            agent_id,
            started_at,
            conversation_journal,
            &mut awaiters,
            &TurnOutcome::Cancelled { source },
            "",
        );
        terminal_seen = true;
    }

    if !terminal_seen {
        // The stream ended with neither a terminal nor a fired cancel — an
        // adapter-contract violation. Synthesize a `Failed { AdapterFailure }`
        // terminal (consistent with the dispatch-failure path) so there is one
        // truncation semantics for every send: the awaited path's caller can't
        // be stranded, and the compose-bar path renders a failed turn rather
        // than silently returning to idle (which read as a successful empty
        // turn). With no awaiters, `synthesize_terminal`'s firing has nothing to
        // send, so the non-awaited path effectively pays only the emit + journal.
        tracing::warn!(
            agent_id = %agent_id,
            channel = %channel,
            "turn stream ended without a terminal TurnEnd and without a fired cancel token — adapter contract violation; synthesizing a failed terminal"
        );
        synthesize_terminal(
            emitter.as_ref(),
            channel,
            turn_id,
            agent_id,
            started_at,
            conversation_journal,
            &mut awaiters,
            &TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                message: "turn stream ended without a terminal event".to_owned(),
            },
            "",
        );
    }

    // A compaction's current-turn waiters are answered here, at stream drain, and
    // only here — never at the terminal event. `Idle` is the right answer because
    // a compaction produces no text: resolving it as `Terminal { Completed, text:
    // "" }` would make the forward path invalidate the forward as an empty
    // source. Drain rather than terminal because `Idle` sends the caller to the
    // session file, and an adapter ends its stream only once it has reaped the
    // process — so this is the first moment that file is settled. Holds for every
    // outcome alike: completed, failed, and cancelled.
    for reply in maintenance_waiters {
        let _ = reply.send(CurrentTurnWait::Idle);
    }

    match shutdown_reply {
        Some(reply) => TurnAfter::Shutdown(reply),
        None if channel_closed => TurnAfter::ChannelClosed,
        None => TurnAfter::Continue,
    }
}

/// Fire an awaited send's completion signal exactly once. Takes the sender so a
/// second call is a no-op; a dropped receiver (caller stopped awaiting) makes
/// `send` return `Err`, which is ignored — consistent with how the actor treats
/// every other dropped reply channel.
fn fire_completion(
    completion: &mut Option<oneshot::Sender<CompletionResult>>,
    outcome: TurnOutcome,
    text: String,
) {
    if let Some(tx) = completion.take() {
        let _ = tx.send(CompletionResult { outcome, text });
    }
}

/// Journal a **dispatcher-synthesized** terminal's outcome, emit its `TurnEnd`, and
/// fire the turn's awaiters — the three things every synthesized terminal must do
/// together. Centralized so a new synthesized-terminal path (a future milestone)
/// can't emit-or-journal-but-forget-to-fire: calling this does all three by
/// construction. A synthesized terminal carries no harness usage/cost/model/effort
/// and no `hydration_key` (there is no harness turn id behind it).
///
/// The outcome is journaled **before** the `TurnEnd` is emitted, in the order the
/// actor gives a failure the harness reports: anything that reads the journal on
/// hearing a turn's end (a wait on a message the window sent, a forward naming
/// it, a conversation read) then finds the cancellation or failure already there,
/// rather than reading the turn's partial reply as if it had finished.
///
/// `journal` is `None` for work that is not part of the user's conversation (a
/// compaction): the terminal is still emitted and the awaiters still fire, only
/// the durable outcome marker is skipped.
///
/// This is **only** for terminals the dispatcher invents (cancel, force-fail,
/// stream-truncation). A real adapter `TurnEnd` is forwarded verbatim through
/// `into_normalized` and fires its awaiters inline — it must not be re-emitted
/// here. With no awaiters present the firing has nothing to send, so the
/// non-awaited compose-bar path effectively pays only the emit + journal.
#[allow(clippy::too_many_arguments)]
fn synthesize_terminal(
    emitter: &dyn EventEmitter,
    channel: &str,
    turn_id: TurnId,
    agent_id: AgentId,
    started_at: DateTime<Utc>,
    journal: Option<&dyn ConversationJournal>,
    awaiters: &mut TurnAwaiters,
    outcome: &TurnOutcome,
    text: &str,
) {
    let ended_at = Utc::now();
    if let Some(journal) = journal {
        journal.record_outcome(turn_id, agent_id, outcome, started_at, ended_at);
    }
    emit_event(
        emitter,
        channel,
        &NormalizedEvent::TurnEnd {
            turn_id,
            outcome: outcome.clone(),
            ended_at,
            usage: None,
            spend: None,
            model: None,
            effort: None,
            hydration_key: None,
        },
        agent_id,
    );
    awaiters.fire(outcome, text);
}

/// Remove a queued message by id from an agent's backlog, returning its payload.
///
/// **Sends only.** This entry point exists to hand the user's text back to the
/// composer, and a queued compaction has no text to hand back — so it is
/// reported `NotRemovable` and, decisively, is checked **before** anything is
/// removed: answering "not queued" while having silently dropped the work would
/// leave the caller unable to restore what it just destroyed. Cancelling a
/// queued compaction is `cancel_send`'s job, which resolves it with the
/// `MessageCancelled` signal the frontend already handles.
fn remove_from_backlog(
    backlog: &mut VecDeque<WorkItem>,
    agent_id: AgentId,
    message_id: MessageId,
) -> Result<RemovedQueuedMessage, RemoveQueuedMessageError> {
    let pos = backlog
        .iter()
        .position(|m| m.message_id == message_id)
        .ok_or(RemoveQueuedMessageError::NotQueued)?;
    if backlog[pos].payload.kind() != TurnKind::Send {
        return Err(RemoveQueuedMessageError::NotRemovable);
    }
    let mut item = backlog
        .remove(pos)
        .expect("position from iter is in bounds");
    // A removed queued message is a user action; resolve any awaitable completion
    // so an accepted awaitable that was removed before running doesn't strand its
    // awaiter (compose-bar items carry no completion, so this is usually a no-op).
    resolve_dropped_completion(
        &mut item,
        TurnOutcome::Cancelled {
            source: CancelSource::User,
        },
    );
    let WorkPayload::Send {
        prompt,
        attachments,
        ..
    } = item.payload
    else {
        unreachable!("non-send payloads were rejected above")
    };
    Ok(RemovedQueuedMessage {
        agent_id,
        send_id: item.send_id,
        prompt,
        attachments,
    })
}

/// Admit `item` to the backlog. Every send joins the queue here, so a send
/// that asked to be announced is announced exactly as it is admitted: before
/// its own `TurnStart`, whether the agent was idle or busy.
fn admit(
    backlog: &mut VecDeque<WorkItem>,
    item: WorkItem,
    emitter: &dyn EventEmitter,
    channel: &str,
    agent_id: AgentId,
) {
    if let Some(announcement) = announcement_of(&item) {
        emit_announcement(
            emitter,
            channel,
            agent_id,
            item.message_id,
            item.send_id,
            announcement,
        );
    }
    backlog.push_back(item);
}

/// What an item's announcement says, when the item asked for one.
struct Announcement {
    /// The text the window shows.
    text: String,
    /// The files attached to a send, shown on its row.
    attachments: Vec<Attachment>,
    /// What kind of work it is, when it is not a message.
    kind: Option<AnnouncedSendKind>,
}

fn announcement_of(item: &WorkItem) -> Option<Announcement> {
    match &item.payload {
        WorkPayload::Send {
            prompt,
            attachments,
            announce_accepted: true,
            ..
        } => Some(Announcement {
            text: prompt.clone(),
            attachments: attachments.clone(),
            kind: None,
        }),
        WorkPayload::Compact {
            announce_accepted: true,
        } => Some(Announcement {
            text: String::new(),
            attachments: Vec::new(),
            kind: Some(AnnouncedSendKind::Compaction),
        }),
        _ => None,
    }
}

fn emit_announcement(
    emitter: &dyn EventEmitter,
    channel: &str,
    agent_id: AgentId,
    message_id: MessageId,
    send_id: SendId,
    announcement: Announcement,
) {
    emit_event(
        emitter,
        channel,
        &NormalizedEvent::SendAccepted {
            message_id,
            send_id,
            text: announcement.text,
            at: Utc::now(),
            kind: announcement.kind,
            attachments: announcement.attachments,
        },
        agent_id,
    );
}

/// The one admission rule for a `FailFast` send arriving while the actor is
/// inside a turn: free once this turn's terminal has passed and nothing is
/// queued, busy otherwise. Both the admission arm and the `PeekAcceptsNow`
/// answer call this, so the two cannot drift. (Idle is its own rule: an empty
/// backlog.)
fn accepts_fail_fast_mid_turn(terminal_seen: bool, backlog: &VecDeque<WorkItem>) -> bool {
    terminal_seen && backlog.is_empty()
}

fn channel_name(agent_id: AgentId) -> String {
    format!("agent:{agent_id}")
}

/// Serialize and emit one `NormalizedEvent`. Log-and-skip on the cosmic
/// serialization failure rather than panic the actor — well-formed events are
/// pure data and never fail to serialize.
fn emit_event(
    emitter: &dyn EventEmitter,
    channel: &str,
    event: &NormalizedEvent,
    agent_id: AgentId,
) {
    match serde_json::to_value(event) {
        Ok(payload) => emitter.emit(channel, payload),
        Err(e) => tracing::error!(
            agent_id = %agent_id,
            error = %e,
            "failed to serialize event — skipping emit (should be unreachable)"
        ),
    }
}

/// Emit a `MessageFailed` for a send that could not start a turn.
/// Emit a live [`NormalizedEvent::UserMessage`] for a backend-originated send,
/// once it is durable. The frontend renders it as a user turn (grouping a fan-out
/// by `send_id`), matching a manual send and the reloaded journal view.
fn emit_user_message(
    emitter: &dyn EventEmitter,
    channel: &str,
    send_id: SendId,
    text: &str,
    attachments: &[Attachment],
    at: DateTime<Utc>,
    agent_id: AgentId,
) {
    emit_event(
        emitter,
        channel,
        &NormalizedEvent::UserMessage {
            send_id,
            text: text.to_owned(),
            at,
            attachments: attachments.to_vec(),
        },
        agent_id,
    );
}

fn emit_message_failed(
    emitter: &dyn EventEmitter,
    channel: &str,
    message_id: MessageId,
    // `Some` only when the send was durably recorded (the post-`record_send`
    // adapter-launch-failure path); `None` for every pre-durable failure, so the
    // frontend invents no transcript row for a send reload can't reconstruct.
    send_id: Option<SendId>,
    agent_id: AgentId,
    error: &str,
    // The typed cause, when the failure is one a caller should act on rather
    // than retry (today only a preflight refusal carries one).
    kind: Option<MessageFailureKind>,
) {
    emit_event(
        emitter,
        channel,
        &NormalizedEvent::MessageFailed {
            message_id,
            send_id,
            agent_id,
            error: error.to_owned(),
            kind,
            at: Utc::now(),
        },
        agent_id,
    );
}

fn emit_message_cancelled(
    emitter: &dyn EventEmitter,
    channel: &str,
    message_id: MessageId,
    send_id: SendId,
    agent_id: AgentId,
) {
    emit_event(
        emitter,
        channel,
        &NormalizedEvent::MessageCancelled {
            message_id,
            send_id,
            agent_id,
            at: Utc::now(),
        },
        agent_id,
    );
}

/// Drop the queued backlog items of `send_id`, emitting `MessageCancelled` for
/// each — the authoritative signal that a not-yet-started send is gone, so the
/// frontend renders its cancellation instead of optimistically guessing.
fn drop_queued_send(
    backlog: &mut VecDeque<WorkItem>,
    send_id: SendId,
    source: CancelSource,
    emitter: &dyn EventEmitter,
    channel: &str,
    agent_id: AgentId,
) {
    backlog.retain_mut(|m| {
        if m.send_id == send_id {
            resolve_dropped_completion(m, TurnOutcome::Cancelled { source });
            emit_message_cancelled(emitter, channel, m.message_id, m.send_id, agent_id);
            false
        } else {
            true
        }
    });
}

/// Drop *all* queued backlog items (the `CancelAgent` "stop agent" path),
/// emitting `MessageCancelled` for each.
fn drop_all_queued(
    backlog: &mut VecDeque<WorkItem>,
    source: CancelSource,
    emitter: &dyn EventEmitter,
    channel: &str,
    agent_id: AgentId,
) {
    for mut item in backlog.drain(..) {
        resolve_dropped_completion(&mut item, TurnOutcome::Cancelled { source });
        emit_message_cancelled(emitter, channel, item.message_id, item.send_id, agent_id);
    }
}

/// Resolve a queued item's awaitable completion (if any) with `outcome` before
/// the item is dropped, so a `send_message_awaiting_completion` caller whose item
/// was accepted into the backlog and then cancelled / abandoned receives a real
/// [`CompletionResult`] rather than a `RecvError`. The post-terminal-drain accept
/// in the `FailFast` enqueue path can briefly queue an awaitable item, so every
/// drop path must honor this — it keeps "an accepted awaitable always resolves"
/// universally true. A no-op for the compose-bar path (no completion sender).
fn resolve_dropped_completion(item: &mut WorkItem, outcome: TurnOutcome) {
    if let Some(tx) = item.completion.take() {
        let _ = tx.send(CompletionResult {
            outcome,
            text: String::new(),
        });
    }
}

/// Recover from `Mutex` poisoning. The only holders are short O(1) map edits
/// that don't panic, so this is defensive only.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// Behavior is exercised from `crates/dispatcher/tests/dispatcher_with_mock.rs`
// (a Cargo integration test compiled against this crate as an external
// consumer) — driving the public command API and asserting on the recorded
// event stream, the same surface the real frontend observes.

#[cfg(test)]
mod fork_safety_tests {
    use super::{AgentSlot, SlotForkSafety, fork_safety_from_slot};

    #[test]
    fn teardown_is_unsafe_and_an_absent_actor_is_safe() {
        // The `Closing` window is real but too short to observe through the
        // public API, so the decision is pinned here instead. Reversing either
        // arm reopens the mid-teardown fork hazard.
        assert!(matches!(
            fork_safety_from_slot(Some(&AgentSlot::Closing {
                removed: false,
                actor: None,
            })),
            SlotForkSafety::Decided(false)
        ));
        assert!(matches!(
            fork_safety_from_slot(None),
            SlotForkSafety::Decided(true)
        ));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        assert!(matches!(
            fork_safety_from_slot(Some(&AgentSlot::Active(tx))),
            SlotForkSafety::AskActor(_)
        ));
    }
}
