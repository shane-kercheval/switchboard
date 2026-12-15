// Wire-format types. Must match the Rust definitions in
// `crates/harness/src/events.rs` and `crates/core/src/{agent,project}.rs`,
// which use `#[serde(tag = "type", rename_all = "snake_case")]`.

export type TurnId = string;
export type AgentId = string;
export type ProjectId = string;
export type MessagePin = { key: string; pinned_at: string };

export type ActivationFailureKind = "project_not_loaded" | "project_locked" | "other";
export type ActivationCommandError = { type: ActivationFailureKind | string; message: string };
export type ActivationFailure = { type: ActivationFailureKind; message: string };

export type FailureKind = "harness_error" | "adapter_failure" | "auth_failure" | "usage_limit";
// Future: "timeout" — added if/when an active per-turn timeout lands.
// `auth_failure` is detected via stream events: Claude's
// `assistant.error == "authentication_failed"` and Codex's
// `turn.failed.error` containing `"401 Unauthorized"`.
// `usage_limit` is the harness refusing the turn because a subscription
// window is exhausted — typed from a structured signal (Codex's
// `task_complete.error.codex_error_info`), never from the prose.
//
// **No surface reads it.** It once fed the usage store, which drew the refused
// window full; that reader is gone, because a refusal cannot say *which* quota
// refused and asking the account can. The kind is still typed: it is the
// structured record of why a turn failed, and recovering that from prose later
// is strictly worse than carrying it now.

// Who initiated a cancellation. Carried on the `cancelled` outcome.
export type CancelSource = "user" | "workflow" | "shutdown";

export type TurnOutcome =
  | { status: "completed" }
  | { status: "failed"; kind: FailureKind; message: string }
  | { status: "cancelled"; source: CancelSource };

// Result of resolving a manual cross-agent forward (`forward_message`). Mirrors
// `ForwardOutcome` in `desktop/src-tauri/src/commands.rs` (`tag = "status"`). The
// backend resolves + composes but does NOT dispatch; the frontend dispatches the
// returned `resolved.body` through the normal send path (so the forward groups,
// cancels, and renders exactly like any send). `resolved.body` is the composed
// message (the frontend can't compose it — the forwarded blocks hold each
// source's resolved output, which only the backend has). `resolved` is always
// complete: a source with no forwardable text invalidates the forward instead
// of being silently skipped. `invalidated` / `cancelled` mean nothing resolved
// (restore the composer).
export type ForwardOutcome =
  | { status: "resolved"; body: string }
  | { status: "invalidated"; reason: string }
  | { status: "cancelled" };

// ContentChunk.kind discriminates rendering. `thinking` carries model reasoning,
// rendered distinct from (and subordinate to) the answer (the `ThinkingWidget`).
// Emitted by Antigravity (live + on reopen) and Claude Sonnet 4.6 (live + on
// reopen). Reasoning that is disk-only is deliberately dropped
// (stale-on-reopen UX). Claude's redaction is per-model: Opus 4.8 redacts the
// text to empty, so its reasoning surfaces only as a non-rendering `liveness`
// event. See docs/harness-behavior.md §3.2 for per-harness reality.
export type ContentKind = "text" | "thinking";

// ToolStarted.kind discriminates tool origin so the UI can label calls
// without scraping the name. `plugin` and `other` are
// reserved-but-not-currently-emitted (a forward-compat pattern).
export type ToolKind = "builtin" | "mcp" | "plugin" | "other";

// Normalized tool-call operation, mirroring Rust `ToolFacet`
// (crates/harness/src/facets.rs — the doc-comments there carry the full
// contract: absolute paths, no line numbers, content caps). The Rust enum is
// `#[non_exhaustive]`, so a renderer branching on `facet_kind` must default
// any unrecognized discriminant to the generic (`other`) path rather than
// rendering blank.
export type ToolFacet =
  | { facet_kind: "edit"; files: EditedFile[] }
  | { facet_kind: "write"; path: string; content: string; truncated: boolean }
  | { facet_kind: "read"; path: string }
  | { facet_kind: "shell"; command: string; cwd?: string | null }
  | { facet_kind: "search"; pattern: string; path?: string | null }
  | { facet_kind: "todo"; items: TodoItem[] }
  | { facet_kind: "mcp"; server: string; tool: string; mutation?: McpMutation }
  | FindingsFacet
  | { facet_kind: "other" };

// A code review delivered as tool input (Claude Code's `ReportFindings`).
// `text` is the review as markdown, built once in Rust: copy uses it verbatim
// so it matches what forward and workflows send. `file` is the model's
// repo-relative label and `line` its claim — display them, never resolve them.
export type FindingsFacet = {
  facet_kind: "findings";
  level?: string | null;
  findings: Finding[];
  text: string;
};

export type Finding = {
  file: string;
  line?: number | null;
  summary: string;
  short_summary?: string | null;
  failure_scenario: string;
  category?: string | null;
  verdict?: "CONFIRMED" | "PLAUSIBLE" | null;
  outcome?: "fixed" | "skipped" | "no_change_needed" | null;
};

// Input-derived requested changes for structurally recognized MCP tools. The
// target is a bounded display label, not a filesystem path or authoritative
// remote snapshot. Unknown mutation discriminants degrade to basic MCP UI.
export type McpMutation =
  | {
      mutation_kind: "text_edit";
      target: string;
      target_truncated: boolean;
      before: string;
      after: string;
      content_truncated: boolean;
    }
  | {
      mutation_kind: "text_creation";
      target: string;
      target_truncated: boolean;
      content: string;
      content_truncated: boolean;
    }
  | {
      mutation_kind: "record_creation";
      target: string;
      target_truncated: boolean;
      fields: McpMutationField[];
      fields_truncated: boolean;
    };

export type McpMutationField = { label: string; value: string };

export type EditedFile = {
  path: string;
  change: EditChange;
  // Empty means content-unavailable (a live Codex edit announces paths
  // without content; the facet is upgraded from the session file at turn
  // end), not "no change".
  edits: EditPair[];
  truncated: boolean;
  // Destination of a rename/move — `path` is the source; after the operation
  // the file lives here. Absent for ordinary edits (Codex-only today; Claude
  // renames via `mv` in Bash, which renders as a shell row).
  moved_to?: string;
};

export type EditChange = "added" | "modified" | "deleted";

export type EditPair = { old: string; new: string };

// `status` is the harness's own vocabulary (opaque); `content` may be a bare
// task id for status-only updates (Claude `TaskUpdate` carries no text).
export type TodoItem = { content: string; status: string };

// `status` and `source` are the harness's own vocabularies (opaque strings),
// so a new value on either never breaks deserialization. `source` names the
// config scope that registered the server ("user" / "claudeai" / …) when the
// harness says; the config loaders report none.
export type McpServerStatus = { name: string; status: string; source?: string };

// One skill the harness has loaded. Claude's `system/init` supplies names
// only; Codex's rollout supplies all three.
export type SkillEntry = { name: string; description?: string; path?: string };

export type PluginEntry = { name: string; version?: string; source?: string };

// One of the harness's run settings, as a display pair — the two wired
// harnesses share no setting names, and the card renders them identically.
export type SettingPair = { label: string; value: string };

// What the harness reports having loaded for a session.
//
// **Every list is optional, and the distinction is load-bearing.** Absent
// means the harness did not report the list at all; an empty array means it
// reported an empty one. Only the absent case may be filled from a config
// registry (the Rust side does that merge), and only the absent case renders
// no section on the card — an empty array is an authoritative zero.
export type SessionInventory = {
  tools?: string[];
  mcp_servers?: McpServerStatus[];
  skills?: SkillEntry[];
  agents?: string[];
  plugins?: PluginEntry[];
  memory_paths?: string[];
  slash_commands?: string[];
  approved_commands?: string[];
  settings?: SettingPair[];
};

// Per-turn usage carried on `turn_end.usage`. `total_cost_usd` is Claude
// Code only (subscription auth has no dollar number for Codex). Tokens are
// not displayed by the current UI per the cost-surface contract; the wire
// format carries them so future versions can surface without a
// wire-break.
export type TurnUsage = {
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens?: number | null;
  cache_creation_input_tokens?: number | null;
  // Harness-reconciled input-side tokens occupying the context window after
  // this turn. The emitting adapter computes it because harnesses count cached
  // tokens differently (Claude: disjoint additions; Codex: a subset already in
  // input_tokens). Context utilization consumes this directly so the frontend
  // formula stays harness-agnostic. `null` where a harness doesn't compute it.
  context_input_tokens?: number | null;
  // Complete occupancy after the final parent call, including only that call's
  // output. Kept distinct from aggregate billing output, which may include
  // auxiliary/subagent work outside the parent's context.
  context_tokens_after_turn?: number | null;
  reasoning_output_tokens?: number | null;
  context_window?: number | null;
  total_cost_usd?: number | null;
};

// Per-turn real-spend attribution — the gate for showing a turn's cost and an
// overage marker inline on the message. Stamped per turn by the adapter, so the
// frontend renders on `real_spend` without a harness check. `real_spend` is the
// harness-agnostic gate (for Claude == `is_overage`, since subscription cost is
// only real money in overage); `is_overage` is the Claude-derived source kept
// distinct so the seam stays honest; `overage_resets_at` (ISO-8601) is the
// credit-window reset for the marker tooltip when reported. Absent/`null` =
// no real-spend info → show neither cost nor marker.
export type TurnSpend = {
  real_spend: boolean;
  is_overage: boolean;
  overage_resets_at?: string | null;
};

// Identifier minted by the dispatcher for every accepted send (idle or
// queued), returned synchronously from `send_message`. The turn later started
// for that message carries the same `message_id` on its `turn_start`, so the
// optimistic user bubble (keyed by `message_id`) can flip to running. A send
// that fails before any turn starts surfaces as `message_failed`.
export type MessageId = string;

// Identifier the frontend mints once per Send action and passes on every
// per-recipient `send_message` call, so a fan-out's turns share it (the
// backend groups the user's message once by `send_id`, and `cancel_send` is
// scoped to it).
export type SendId = string;

// One staged file attached to a send. Mirrors the Rust `switchboard_core::Attachment`
// wire shape. `kind` drives the chip label prefix and thumbnail-vs-filename
// rendering; `"unknown"` is the cross-version fallback for a kind a newer build
// wrote that this build doesn't recognize (renders as a generic file).
export type AttachmentKind = "image" | "text" | "file" | "unknown";

export type Attachment = {
  label: string;
  kind: AttachmentKind;
  path: string;
  // Where the file was when this send was dispatched, if that differs from
  // where it lives now. Persisted metadata the frontend never sets — only a
  // migration writes it, and only the backend's send/turn correlation reads it.
  // Present here because this type mirrors the Rust wire shape, and dropping
  // the field on a round-trip would silently discard it.
  dispatched_path?: string;
  original_name: string;
};

// Result of staging a dropped file (`stage_attachment`): the staged absolute
// path plus the original basename. The frontend assigns `label`/`kind` and
// builds the full `Attachment` from these.
export type StagedAttachment = {
  path: string;
  original_name: string;
};

export type NormalizedEvent =
  | {
      type: "turn_start";
      turn_id: TurnId;
      message_id: MessageId;
      // The originating send's id, shared across a fan-out's recipients. Lets the
      // live UI group concurrent turns of one send side-by-side even when the
      // frontend didn't originate the send (e.g. a workflow dispatch), which has
      // no local `pending_sends` entry to derive the grouping from.
      send_id: SendId;
      started_at: string;
    }
  // A user-side message a workflow `send` dispatched to this agent (the frontend
  // has no optimistic user turn for a backend-originated send). The reducer turns
  // it into a user turn; a fan-out's recipients share `send_id` so they group into
  // one user row + per-recipient columns. Manual sends don't use this.
  // `attachments` is absent for a send without any.
  | {
      type: "user_message";
      send_id: SendId;
      text: string;
      at: string;
      attachments?: Attachment[];
    }
  // A send another client made (an orchestrator over MCP) was accepted into
  // this agent's queue. Arrives before the send's `turn_start`, idle or busy;
  // the window turns it into the same pending entry and queued row it creates
  // for its own sends. The window's own sends never carry it.
  // `kind` says what was admitted when it is not a message: a compaction
  // another client asked for, shown as the compaction row the Compact button
  // makes, with no user row. Absent for a message.
  | {
      type: "send_accepted";
      message_id: MessageId;
      send_id: SendId;
      text: string;
      at: string;
      kind?: "compaction";
      // The files attached to the send; absent when there are none.
      attachments?: Attachment[];
    }
  | { type: "content_chunk"; turn_id: TurnId; kind: ContentKind; text: string }
  // Content-free liveness signal: the harness is still alive mid-turn but
  // produced no renderable content (e.g. Claude Opus 4.8's redacted thinking
  // deltas). Re-arms the per-turn heartbeat; renders nothing.
  | { type: "liveness"; turn_id: TurnId }
  // A task the turn started (Claude only): a sub-agent it delegated to,
  // whether it waits on it or runs it in the background, or a command it runs
  // in the background. Each event is a sign of life that re-arms the heartbeat
  // like `liveness`; none renders in the transcript. The runtime tracks open
  // tasks for the footer.
  // `tool_use_id` names the tool call that started the task: a sub-agent the
  // agent waits on keeps that call running; a background launch closes it.
  | {
      type: "task_started";
      turn_id: TurnId;
      task_id: string;
      description: string;
      tool_use_id?: string;
    }
  // What a running task is doing now (a sub-agent's current step).
  | { type: "task_progress"; turn_id: TurnId; task_id: string; activity: string }
  // A task finished, whatever its status.
  | { type: "task_ended"; turn_id: TurnId; task_id: string }
  // Early dedup identity for the in-flight turn (Claude). The reducer stamps
  // `hydration_key` onto the live turn so a concurrent disk re-read collapses
  // against it instead of duplicating. `hydration_key` is the first assistant
  // message id — the same value `turn_end` carries.
  | { type: "turn_identity"; turn_id: TurnId; hydration_key: string }
  | {
      type: "tool_started";
      turn_id: TurnId;
      tool_use_id: string;
      kind: ToolKind;
      name: string;
      // serde_json::Value on the Rust side; arbitrary JSON shape here.
      input: unknown;
      facet: ToolFacet;
    }
  | {
      type: "tool_completed";
      turn_id: TurnId;
      tool_use_id: string;
      output: string;
      is_error: boolean;
    }
  // Late facet enrichment for an already-rendered tool call, emitted before
  // the turn's `turn_end`. Codex-only today: its live `file_change` item
  // carries paths but no content, so edit content arrives from the turn-end
  // session-file re-read. The reducer swaps the matching item's facet in
  // place; an unmatched `tool_use_id` is dropped.
  | {
      type: "tool_facet_updated";
      turn_id: TurnId;
      tool_use_id: string;
      facet: ToolFacet;
    }
  | {
      type: "turn_end";
      turn_id: TurnId;
      outcome: TurnOutcome;
      ended_at: string;
      usage?: TurnUsage | null;
      spend?: TurnSpend | null;
      // The model and reasoning effort this turn ran on, for the per-turn
      // transcript footer. `model` populated for all model-reporting
      // harnesses. Claude Code, Codex and Antigravity can report `effort`.
      // Absent fields do not render.
      model?: string | null;
      effort?: string | null;
      // Stable hydration key — the same per-turn id this turn carries on disk,
      // so the hydrate merge can recognize a turn that streamed live and is
      // later re-read as one turn. Claude: the *first* non-subagent assistant
      // message.id (distinct from the cost-join's final id, parse-invariant so a
      // mid-flight re-read dedups correctly). Codex: the turn's
      // `turn_context.turn_id`, read from the session file when the turn ends.
      // Absent for Antigravity, and for a Codex turn that ended without that
      // read (Codex exited mid-turn, its output broke off or couldn't be
      // parsed): a re-read then duplicates it (harness-behavior G44).
      hydration_key?: string | null;
    }
  | { type: "rate_limit_event"; agent_id: AgentId; info: unknown }
  // The `/context` breakdown for one agent, from a report run. Agent-scoped:
  // it describes the agent's window, not the maintenance turn that measured
  // it, so it lands on runtime state rather than in the transcript.
  | { type: "context_report"; agent_id: AgentId; report: ContextReport; at: string }
  | {
      type: "session_meta";
      agent_id: AgentId;
      model: string;
      harness_version: string;
      inventory: SessionInventory;
      raw: unknown;
    }
  // Emitted by the dispatcher as the last event on the per-agent channel
  // for a dispatch — immediately before the dispatcher's internal idle
  // guard drops. Two contracts the frontend may rely on:
  //   1. Channel-ordering: no further events arrive for this dispatch.
  //   2. Sendability: when this event is processed, a fresh send to the
  //      same agent will not return `Busy`.
  // The frontend's compose-bar gates Send enablement on
  // `runtimes[recipient].run_status === "idle"`; `agent_idle` is the
  // sole event that flips `run_status` from `processing` back to `idle`
  // (the only path out of `processing` — see `AgentRuntime.run_status`
  // docstring in `src/lib/state/types.ts` for the full state machine).
  | { type: "agent_idle"; agent_id: AgentId }
  // A send failed before any turn started (journal write failed, or the
  // adapter failed to launch pre-`turn_start`). Keyed by `message_id` — there
  // is no live turn. Carries no prompt; the frontend still holds the
  // optimistically-rendered text and marks that bubble failed.
  | {
      type: "message_failed";
      message_id: MessageId;
      // The **durably recorded** send this failure belongs to, or `null` if the
      // send never reached the journal. When set, a backend-originated send
      // (workflow) attaches its failed marker via this; when `null` it renders no
      // row (reload can't reconstruct an unrecorded send). Manual sends ignore it
      // and resolve via `pending_sends`.
      send_id: SendId | null;
      agent_id: AgentId;
      error: string;
      // The typed cause when the failure is one a caller should act on
      // rather than retry (the harness session held by another process).
      // Absent for every other failure.
      kind?: "session_in_use";
      at: string;
    }
  // A queued send was cancelled before it started (its backlog item was dropped
  // by cancel_send / cancel_agent). Carries `message_id` plus the originating
  // `send_id`, with no `turn_id`. The authoritative signal that a not-yet-started
  // send is gone — the frontend renders its cancelled row from this rather than
  // optimistically guessing.
  | {
      type: "message_cancelled";
      message_id: MessageId;
      send_id: SendId;
      agent_id: AgentId;
      at: string;
    };

// Synthetic reducer input — fired by the state module's heartbeat timer when
// no per-turn activity has been observed for HEARTBEAT_TIMEOUT_MS while a turn
// is in flight. It does NOT fail the turn: a silent-but-alive turn still holds
// the backend's busy-lock, so the frontend only surfaces the silence by
// setting a transient `quiet_since` timestamp on the agent runtime (cleared on
// the next activity event, or on turn end). Real stream death is failed by the backend.
//
// Lives on the reducer-input union (not the wire-format `NormalizedEvent`)
// because it's frontend-synthesized, not emitted by the dispatcher. The
// `at` timestamp is supplied by the caller (the state module's timer
// callback) at fire time — keeping the reducer pure (no `new Date()`
// inside `reduce()`).
export type HeartbeatTimeout = { type: "heartbeat_timeout"; turn_id: TurnId; at: string };

export type ParseWarning = { line_number: number; reason: string };

export type SessionMetaInfo = {
  model: string;
  harness_version: string;
  inventory: SessionInventory;
};

// Wire shape of `crate::transcript::Turn` — matches the in-state `Turn`
// shape but is separate so the on-the-wire deserialization is explicit
// and the state module can defensively normalize.
export type LoadedTurn =
  | { role: "user"; turn_id: TurnId; agent_id: AgentId; started_at: string; text: string }
  | {
      role: "agent";
      turn_id: TurnId;
      agent_id: AgentId;
      send_id?: SendId | null;
      send_correlation?: "durable_link" | "positional" | null;
      started_at: string;
      ended_at?: string | null;
      status: "streaming" | "complete" | "failed";
      items: LoadedTurnItem[];
      usage?: TurnUsage | null;
      // Per-turn cost/overage re-joined from the turn-metadata sidecar on
      // reopen. Present only on real-spend turns that were persisted; absent
      // for normal-quota and pre-feature turns (render neither cost nor marker).
      spend?: TurnSpend | null;
      // Per-turn model + effort reconstructed by the backend from the harness
      // session file (not a sidecar — harness-owned). `model` for all
      // model-reporting harnesses. Claude Code, Codex and Antigravity can report `effort`.
      // Absent fields do not render.
      model?: string | null;
      effort?: string | null;
      // Stable hydration key (re-parse-invariant): the hydrate merge dedups on
      // it so re-reading a session file never duplicates this turn. Absent for
      // keyless harnesses (Antigravity) — the merge falls back to `turn_id`.
      hydration_key?: string | null;
      // The `hydration_key` of the pre-compaction fragment this turn continues
      // (Claude; absent everywhere else). Live, the whole dispatch is ONE turn
      // keyed by the first fragment's key, so a re-read's continuation matches
      // no resident by key — this link lets the hydrate merge collapse it into
      // the resident that already carries its content instead of duplicating.
      continuation_of?: string | null;
    };

export type LoadedTurnItem =
  | { item_kind: "text"; kind: ContentKind; text: string }
  | {
      item_kind: "tool";
      tool_use_id: string;
      kind: ToolKind;
      name: string;
      input: unknown;
      facet: ToolFacet;
      output?: string | null;
      is_error?: boolean | null;
      warnings?: ParseWarning[];
      started_at: string;
      completed_at?: string | null;
    };

// Hydrate reducer input — frontend-synthesized per agent from a
// `load_project_conversation` reply. Per-agent scope. Non-destructive: existing in-flight
// turns + already-populated runtime metadata are preserved (live > disk).
//
export type Hydrate = {
  type: "hydrate";
  agent_id: AgentId;
  turns: LoadedTurn[];
  meta?: SessionMetaInfo | null;
  last_rate_limit?: unknown;
  /// Model captured with `last_rate_limit` in the metadata sidecar.
  last_rate_limit_model?: string | null;
  /// Capture time of `last_rate_limit` from the metadata sidecar (see
  /// Rust `LoadedTranscript::last_rate_limit_as_of`). `null` when the value is
  /// live or class-B.
  last_rate_limit_as_of?: string | null;
  /// Capture time of `meta.inventory` from the metadata sidecar (see
  /// Rust `LoadedTranscript::meta_as_of`).
  meta_as_of?: string | null;
  /// The newest `/context` breakdown from this agent's session file, and when
  /// the harness took it. Fills `AgentRuntime.last_context_report` only when the
  /// runtime has none — live > disk, like `meta` and `last_rate_limit`.
  last_context_report?: ContextReport | null;
  last_context_report_at?: string | null;
};

export type ReducerInput = NormalizedEvent | HeartbeatTimeout | Hydrate;

// Internal state types (Turn, AgentRuntime, etc.) live in
// `src/lib/state/types.ts`. This file is wire-format-only.

/// One forward source as the backend receives it — the agent plus the project
/// that owns it. Mirrors `ForwardSourceRef` in `desktop/src-tauri/src/commands.rs`.
/// Lives here rather than in the held-forward UI store because it is a wire
/// shape: `api.ts` must not import its request types from a UI module.
export type ForwardSourceRef = { agent_id: AgentId; project_id: ProjectId };

export type HarnessKind = "claude_code" | "codex" | "antigravity";

/// State of the `which`-on-PATH binary probe for a single harness.
/// - `"checking"`: probe in flight (the initial value at mount). Form
///   gating treats this as not-selectable (silent disable — no scary
///   "Checking…" copy) so a user racing the probe can't submit before
///   the result lands. Fail-closed by type, not by polite hope.
/// - `"available"`: probe completed positively.
/// - `"missing"`: probe completed negatively.
/// `probe_failed` is deliberately distinct from `missing`: the check errored, so
/// we don't know whether the CLI is there. Collapsing the two is what tells a
/// user to install software they already have. Gating treats both as
/// unselectable; only the rendered *reason* differs.
export type BinaryState = "available" | "missing" | "checking" | "probe_failed";

/// Frontend availability surface. Tracks binary presence only — auth is
/// **not** a frontend concern in v1: a logged-out harness is discovered
/// reactively when the user sends, surfaced as an `AuthFailure` turn in
/// the transcript (with an authored actionable message per adapter). No
/// proactive banner, no picker gate on auth grounds.
///
/// The backend `check_*_auth` Tauri commands exist for the getting-started
/// surface (no-project state) to consume; nothing in the working UI calls
/// them.
export type HarnessAvailability = {
  harness: HarnessKind;
  binary: BinaryState;
};

/// Install status of a harness CLI for the getting-started surface.
/// Where the PATH used for a detection probe came from. `capturing` means the
/// login-shell read is still in flight and the result is provisional;
/// `fallback` means that read failed and detection is running against a
/// best-guess PATH, so a negative result may be wrong.
export type PathSource = "capturing" | "login_shell" | "fallback";

/// A probe that could not run at all — an IPC failure, not an answer about the
/// CLI. Distinct from `{ installed: false }`, which asserts the CLI is absent.
/// Conflating them is what makes a transient hiccup render as "Not installed"
/// with a Setup guide for software the user already has.
export type HarnessProbeError = "probe_failed";

/// Result of a user-initiated recheck (the UI's "Refresh" button, which
/// discards the cached PATH and re-reads it — stronger than an ordinary
/// refresh, which re-probes against the PATH already held). Discriminated
/// rather than a bare
/// `PathSource` because "the re-read reported a degraded PATH" and "the re-read
/// couldn't run at all" are different things to tell the user — only the first
/// is about their shell, and collapsing them is what made the old message blame
/// the wrong subsystem.
export type RecheckOutcome = { kind: "path"; source: PathSource } | { kind: "failed" };

/// Mirrors the Rust `HarnessInstallStatus`. A missing binary is
/// `installed: false` with `version: null` — data, not an error.
export type HarnessInstallStatus = {
  installed: boolean;
  version: string | null;
  path_source: PathSource;
};

/// Mirror of the Rust `SessionLocator` (externally tagged enum) — the identity
/// Switchboard uses to find and resume a harness's conversation. Most harnesses
/// identify a session by one UUID (`{ uuid }`); Codex needs a thread-id string
/// plus the local date its rollout file is partitioned under (`{ codex }`).
export type SessionLocator =
  | { uuid: string }
  | { codex: { thread_id: string; partition_date: string } };

export type AgentSelection = {
  model: string | null;
  effort: string | null;
  model_choices: string[];
  effort_choices: string[];
};

/// The parts of an agent's selection the user changed. An absent key leaves
/// that part as it is, so another client's change to a different setting
/// survives the save; `null` resets the model or effort to the harness default.
export type AgentSelectionChanges = Partial<AgentSelection>;

/// The window's answer to the backend's request to get a project ready for a
/// turn another client is about to start.
export type DesktopSyncAck =
  | { status: "ready"; listening_agents: AgentId[] }
  | {
      status: "local_fork_ready";
      project_id: ProjectId;
      fork_id: AgentId;
      send_id: SendId;
      listening_agents: AgentId[];
    }
  | { status: "failed"; message: string };

/// A fork the backend's readiness request carries: another client branched
/// `source_agent_id` into `fork_id` and is about to send the fork its first
/// message, so the window places the fork and reads its earlier conversation
/// before it answers.
export type DesktopSyncFork = {
  fork_id: AgentId;
  source_agent_id: AgentId;
  local_send_id?: SendId;
};

/// The backend's request to get a project ready for a turn another client is
/// about to start, as the event and the waiting-requests fetch carry it.
export type DesktopSyncRequest = {
  request_id: string;
  project_id: ProjectId;
  fork?: DesktopSyncFork;
};

// Mirror of `crates/core::AgentRecord`. `session_locator` is `null` for
// harnesses that assign their own session id at runtime (Codex and Antigravity)
// until the first dispatch captures it; for Claude Code it's
// pre-generated at registration time as a `{ uuid }` locator.
export type AgentRecord = {
  id: AgentId;
  project_id: ProjectId;
  name: string;
  harness: HarnessKind;
  session_locator: SessionLocator | null;
  created_at: string;
  // The user's selected model + reasoning effort (intent), shown in the sidebar.
  // `null`/absent when the user hasn't chosen one (the harness applies its own
  // default) or for a pre-feature agent.
  model: string | null;
  effort: string | null;
  model_choices: string[];
  effort_choices: string[];
  // Set on an agent created by forking: the parent session this branch resumes
  // from until it has a session of its own. Stays set after the fork
  // materializes (it doubles as durable lineage), so it is NOT a reliable
  // "still unmaterialized" signal on its own — pair it with session info.
  // `null`/absent for every agent that wasn't forked.
  forked_from_session?: string | null;
};

export type ProjectSummary = {
  id: ProjectId;
  name: string;
  created_at: string;
};

// Mirror of Rust `ProjectListing` (`desktop/src-tauri/src/commands.rs`) — one row of
// the flat cross-directory project list. `directory` is the project's working
// directory (label + spawn cwd), recorded whether or not it currently exists;
// `directory_available` says whether it does. `last_activity` is the
// recency-ordering key (journal mtime or `created_at`).
export type ProjectListing = {
  id: ProjectId;
  name: string;
  created_at: string;
  directory: string;
  directory_available: boolean;
  last_activity: string;
  // The archive flag from `workspace.yaml` governs admission and project visibility.
  archived: boolean;
  archive_revision?: number;
};

// Whether a project can be dispatched into. The one question most callers ask,
// kept as a helper so each doesn't re-derive it.
export function projectIsAvailable(listing: { directory_available: boolean }): boolean {
  return listing.directory_available;
}

// Mirror of Rust `WorkspaceStatus`. `persistable === false` means an existing
// `workspace.yaml` couldn't be read this session — surfaced distinctly from a
// fresh install so a transient read error doesn't lure the user into archiving
// projects whose flag then silently fails to save.
export type WorkspaceStatus = {
  persistable: boolean;
};

// --- Git view (mirror of `switchboard_git` model + `desktop/src-tauri` RepoListing) --
// Branch-primary, two-level status (see the crate docs): branch-level signals on
// BranchView/RemoteBranchView, worktree-level on WorktreeView. `null` fields are
// the Rust `Option::None` ("couldn't determine") wire form.

// Mirror of Rust `SyncState` (`#[serde(tag = "kind", rename_all = "snake_case")]`)
// — a branch's position vs. its own upstream. `local_only` (never pushed) is
// deliberately distinct from `unknown` (couldn't compute).
export type SyncState =
  | { kind: "in_sync" }
  | { kind: "ahead"; commits: number }
  | { kind: "behind"; commits: number }
  | { kind: "diverged"; ahead: number; behind: number }
  | { kind: "local_only" }
  | { kind: "unknown" };

export type WorktreeWarning = "orphaned" | "prunable";

export type WorktreeView = {
  path: string;
  dirty: boolean;
  untracked: boolean;
  detached_hash: string | null;
  warning: WorktreeWarning | null;
};

// Mirror of Rust `BehindBase` — commits the default branch has that a branch
// lacks. `not_computed` (an older branch whose count was skipped to keep the
// read fast) is deliberately distinct from `unknown` (couldn't determine).
export type BehindBase =
  | { kind: "count"; commits: number }
  | { kind: "unknown" }
  | { kind: "not_computed" };

export type BranchView = {
  name: string;
  upstream: string | null;
  sync: SyncState;
  behind_base: BehindBase;
  merged: boolean | null;
  dangling: boolean;
  github_url: string | null;
  worktree: WorktreeView | null;
  last_commit_at: string | null;
};

// Remote branches carry only the cleanup status signals (merged, behind_base),
// plus optional hosting metadata — the local-branch fields are meaningless for
// a remote-tracking ref.
export type RemoteBranchView = {
  name: string;
  github_url: string | null;
  merged: boolean | null;
  behind_base: BehindBase;
  last_commit_at: string | null;
};

export type RepoView = {
  root: string;
  name: string;
  default_branch: string | null;
  available: boolean;
  is_bare: boolean;
  last_commit_at: string | null;
  local_branches: BranchView[];
  remote_branches: RemoteBranchView[];
  detached_worktrees: WorktreeView[];
};

// Mirror of Rust `LinkedProject` — a Switchboard project linked to a worktree by
// exact path-match.
export type LinkedProject = {
  id: ProjectId;
  name: string;
  directory: string;
};

// Mirror of Rust `RepoListing`. `repo` is the git read-model verbatim;
// `linked_projects` is a worktree-path → projects map joined at render time
// (linking is computed on the backend, kept alongside rather than nested into
// `RepoView`).
export type RepoListing = {
  repo: RepoView;
  linked_projects: Record<string, LinkedProject[]>;
};

// Mirror of Rust `ChangeKind` / `ChangedFile` — one changed file in a worktree,
// for the diff panel's file list.
export type ChangeKind = "modified" | "added" | "deleted" | "renamed" | "untracked";

export type ChangedFile = {
  path: string;
  change: ChangeKind;
  // Added/removed line counts; null = not line-countable (binary or past the
  // diff size cap), distinct from a real 0.
  additions: number | null;
  deletions: number | null;
};

// Mirror of Rust `CommitChanges` — one selected commit's body and changed files,
// plus whether the commit still resolved. `found: false` (with `body: null` and
// empty `files`) means the commit is gone (gc'd / branch force-updated),
// distinct from a real commit that changed nothing.
export type CommitChanges = {
  found: boolean;
  body: string | null;
  files: ChangedFile[];
};

// Mirror of Rust `BranchComparison` — the stable baseline and file list for a
// PR-style comparison from a merge base through a branch tip or live worktree.
export type BranchComparison = {
  base_name: string;
  base_label: string;
  merge_base_oid: string;
  head_oid: string;
  includes_worktree: boolean;
  files: ChangedFile[];
};

// Mirror of Rust `FileDiff` / `DiffHunk` / `DiffLine` / `DiffLineKind` — a file's
// working-tree diff as structured hunks (built from libgit2's structured diff, not
// parsed from unified text). The frontend renders rows directly from this.
export type DiffLineKind = "context" | "added" | "removed";

export type DiffLine = {
  origin: DiffLineKind;
  // Present only on the side where the line exists (added → old null; removed → new null).
  old_lineno: number | null;
  new_lineno: number | null;
  // Line text, without the +/-/space marker and without the trailing newline.
  content: string;
};

export type DiffHunk = {
  header: string;
  lines: DiffLine[];
};

export type FileDiff = {
  path: string;
  // Binary change: `hunks` is empty; the UI shows a placeholder instead of a body.
  binary: boolean;
  // The diff exceeded the render cap and was cut off (a prefix is still shown).
  truncated: boolean;
  // The file is past the inline-diff size limit and was never rendered (distinct
  // from `truncated`: nothing is shown, not a prefix). `too_large_bytes` is the
  // file size for the "open externally" message; null whenever `too_large` is false.
  too_large: boolean;
  too_large_bytes: number | null;
  hunks: DiffHunk[];
};

// Mirror of Rust `GitCommitSummary` — one commit's summary line for the branch
// commit list. `null` fields are the Rust `Option::None` wire form (e.g. a
// non-UTF-8 author identity). `authored_at` is RFC-3339.
export type GitCommitSummary = {
  oid: string;
  short_oid: string;
  subject: string;
  author_name: string | null;
  author_email: string | null;
  authored_at: string | null;
  branch_work: boolean;
  // True when this local commit isn't on its upstream yet ("not pushed").
  unpushed: boolean;
};

// Mirror of Rust `CommitRangeKind` (a bare snake_case string on the wire).
// Unpushed commits are flagged per-commit within the `recent` range rather than
// being their own kind.
export type CommitRangeKind = "recent" | "incoming";

// Mirror of Rust `GitCommitRange` — a capped, labelled slice of a branch's
// history (the local `recent` list, plus `incoming` when the upstream is ahead).
export type GitCommitRange = {
  kind: CommitRangeKind;
  label: string;
  commits: GitCommitSummary[];
  truncated: boolean;
};

// Mirror of Rust `BranchKind` — which ref namespace a commit read targets.
export type BranchKind = "local" | "remote";

// How the diff panel lays out a file's changes. Persisted in `config.yaml`.
export type DiffStyle = "side_by_side" | "unified";

// Mirror of Rust `Preferences` (`desktop/src-tauri/src/preferences.rs`) — backend-owned
// `config.yaml`. `editor_command` defaults to "code"; null → OS default
// folder-open. `terminal_app` defaults to "Terminal"; `diff_style` defaults to
// "unified". `show_builtin_prompts` and `show_builtin_workflows` default to true
// and independently control whether examples appear in their respective pickers.
// `claude_chrome_enabled` defaults to false (Claude agents get browser tools via
// the Claude in Chrome extension; Claude-only, since Codex's equivalent is
// configured in the ChatGPT desktop app).
// `auto_reading_mode` defaults to false (a send or workflow launch puts that
// project into reading mode automatically; frontend-consumed only).
// Theme is NOT here — it stays in frontend localStorage (a device-local concern).
export type Preferences = {
  editor_command: string | null;
  terminal_app: string;
  diff_style: DiffStyle;
  show_builtin_prompts: boolean;
  show_builtin_workflows: boolean;
  claude_chrome_enabled: boolean;
  auto_reading_mode: boolean;
  notify_on_completion: boolean;
  notify_while_focused: boolean;
  agent_defaults: Record<
    HarnessKind,
    {
      model_choices: string[];
      effort_choices: string[];
      default_model: string | null;
      default_effort: string | null;
    }
  >;
};

// Mirror of Rust `NotificationAvailability` (`desktop/src-tauri/src/notification.rs`).
// Whether macOS will actually show a notification — distinct from the in-app
// preference, and the only way to explain the silent failures: a denied
// permission, every presentation channel switched off in System Settings, and an
// unsigned/unbundled build all look identical from inside the app.
// `unavailable` is the expected state under `make dev`, not an error.
export type NotificationAvailability =
  | "available"
  | "not_determined"
  | "suppressed"
  | "unavailable";

// Mirror of Rust `ProjectConversation` / `ConversationItem` / `OutcomeStatus` /
// `AgentConversationMeta` (`desktop/src-tauri/src/commands.rs`). The post-restart
// unified history: the three `ConversationItem` kinds are disjoint sources
// (user messages ← journal, agent content ← harness files, outcome markers ←
// journal), so there is no cross-source dedup. Items arrive pre-sorted by
// timestamp (user message before its content/markers at equal instants).
export type OutcomeStatus = "cancelled" | "failed";

export type ConversationItem =
  | {
      kind: "user_message";
      // Render identity: the journal `send_id` for a dispatched send, or a
      // parser-generated harness `turn_id` for an imported prompt. The imported
      // form changes on reparse and must not back persistent annotations.
      id: string;
      // Grouping key for a fan-out. Null for an imported prompt that predates
      // journaling (an attached session's history) — it has no journal Send.
      send_id?: string | null;
      agent_ids: AgentId[];
      text: string;
      // Files attached to this send, from the grouped journal `Send` (identical
      // across a fan-out's recipients). The backend always sends this (possibly
      // empty); optional here to match the additive-field style of this union and
      // tolerate pre-feature fixtures/blobs. Absent for an imported prompt.
      attachments?: Attachment[];
      at: string;
    }
  | {
      kind: "agent_turn";
      turn_id: TurnId;
      agent_id: AgentId;
      // Assigned by the backend merge: a durable key-join on `hydration_key`
      // (`TurnLink`) where one exists, positional fallback otherwise — so a
      // historical fan-out's responses group by `send_id` exactly like live ones.
      // Null when neither resolves a send (pre-journal history, keyless with no
      // positional match, or a declined anomalous link).
      send_id?: SendId | null;
      // Authority behind `send_id`. Persistent message annotations may trust a
      // durable link, but positional grouping is display-only best effort.
      send_correlation?: "durable_link" | "positional" | null;
      started_at: string;
      ended_at?: string | null;
      status: "streaming" | "complete" | "failed";
      items: LoadedTurnItem[];
      usage?: TurnUsage | null;
      // Per-turn model + effort reconstructed from the harness session file —
      // same source + meaning as `LoadedTurn.model`/`effort`. Carried so the
      // footer's model survives restart.
      model?: string | null;
      effort?: string | null;
      // Per-turn cost/overage re-joined from the turn-metadata sidecar on
      // reopen — same source + meaning as `LoadedTurn.spend`.
      spend?: TurnSpend | null;
      // Stable hydration key — same source + meaning as `LoadedTurn.hydration_key`.
      hydration_key?: string | null;
      // Compaction-continuation link — same source + meaning as
      // `LoadedTurn.continuation_of`.
      continuation_of?: string | null;
    }
  | {
      kind: "outcome";
      turn_id: TurnId;
      send_id: string;
      agent_id: AgentId;
      status: OutcomeStatus;
      reason?: string | null;
      // The `FailureKind` wire string of a failed outcome, untyped on the wire
      // so a kind journaled by a newer build still arrives; narrowed where it
      // is consumed. Absent for a cancellation or an older journal record.
      failure_kind?: string | null;
      at: string;
    }
  | {
      // A harness-recorded inter-turn event (currently only compaction), sourced
      // from one agent's session file. Agent-scoped (`agent_id`) — rendered as a
      // per-agent marker, never correlated to a send. `id` is the harness
      // `turn_id` (stable render identity, not a send key).
      kind: "system_marker";
      id: string;
      agent_id: AgentId;
      marker: SystemMarker;
      at: string;
    };

// Mirror of Rust `SystemMarker` (`crates/harness/src/transcript.rs`,
// `#[serde(tag = "marker_kind")]`). Discriminated union so a future marker kind
// lands additively; reducers default-branch on an unknown `marker_kind`.
// `slash_command` is a state-changing slash command the harness recorded (Claude's
// bare `/compact`; other commands added as their shapes are observed) — shown so
// the user sees it ran, but non-correlating.
export type SystemMarker =
  // `summary` is null when the harness wrote no readable recap (Codex encrypts
  // its own), and the marker then renders as its label alone. `context_after`
  // is how full the context is once the compaction is done, when the session
  // file recorded it; the sidebar's context bar reads it after a reopen. Its
  // `window` is null for Claude, whose file records none.
  | {
      marker_kind: "compaction";
      summary: string | null;
      context_after: { tokens: number; window: number | null } | null;
    }
  | { marker_kind: "slash_command"; command: string }
  // A `/context` run recorded in the session file. Renders nothing — a report is
  // not conversation — and exists so a reopened project can fill the breakdown
  // panel from the latest one, stamped "as of" the marker's time.
  | { marker_kind: "context_report"; report: ContextReport }
  // A Codex fork whose inherited history couldn't be shown. `rollout_id` is the
  // Codex session file the chain broke at, which may be a grandparent's.
  | {
      marker_kind: "inherited_history_unavailable";
      reason: InheritedHistoryGap;
      rollout_id: string;
    };

// Mirror of Rust `InheritedHistoryGap` (`crates/harness/src/transcript.rs`). A
// reason this build doesn't know still renders, with general wording
// (`inheritedHistoryNotice`).
export type InheritedHistoryGap = "not_found" | "changed" | "ambiguous" | "cycle" | "too_deep";

// Mirror of Rust `ContextReport` (`crates/harness/src/context_report.rs`).
//
// Every optional list is `skip_serializing_if = "Vec::is_empty"` on the Rust
// side, so an absent key means an empty list rather than an unknown one — the
// opposite of `SessionInventory`'s `Option<Vec<_>>`, and deliberately: a report
// is a single measurement of one moment, with no config loader to merge against.
export type ContextReport = {
  model?: string | null;
  // Tokens occupied and the window's size. Absent when neither decoder found
  // them; the panel then shows the raw text alone.
  total_tokens?: number | null;
  max_tokens?: number | null;
  // In the CLI's own order. **No percentage field** — every percentage the
  // panel shows is `tokens / max_tokens`, the same arithmetic the CLI does.
  categories?: ContextCategory[];
  // `detail` is the MCP server; the panel groups on it.
  mcp_tools?: ContextItem[];
  // `name` is the file's full path, `detail` its type.
  memory_files?: ContextItem[];
  agents?: ContextItem[];
  skills?: ContextItem[];
  // The markdown the CLI printed, verbatim and always present.
  raw: string;
  // Neither decoder could read the report. The panel shows `raw` and says so.
  unparsed?: boolean;
};

export type ContextCategory = {
  name: string;
  tokens: number;
  // The CLI's own classification — observed `used`, `deferred`, `buffer`,
  // `free`. Opaque on purpose: an unrecognized kind must still render under its
  // own name rather than be assigned a meaning.
  kind?: string;
  approximate?: boolean;
};

export type ContextItem = {
  name: string;
  detail?: string | null;
  tokens: number;
  // The CLI rounded this count (`~30`, `< 20`) and the exact value is lost.
  // Only the markdown fallback sets it.
  approximate?: boolean;
};

// Per-agent metadata carried alongside the merged items. `warnings` and
// `load_error` are agent-scoped: one agent's transcript failing to load leaves
// its `load_error` set (and turns absent) while the rest of the project still
// renders.
export type AgentConversationMeta = {
  agent_id: AgentId;
  meta?: SessionMetaInfo | null;
  last_rate_limit?: unknown;
  /// Model captured with `last_rate_limit` in the metadata sidecar.
  last_rate_limit_model?: string | null;
  /// Capture time of `last_rate_limit` from the metadata sidecar (ISO-8601);
  /// `null`/absent for live or class-B sources. See
  /// Rust `LoadedTranscript::last_rate_limit_as_of`.
  last_rate_limit_as_of?: string | null;
  /// Capture time of `meta.inventory` from the metadata sidecar. See
  /// Rust `LoadedTranscript::meta_as_of`.
  meta_as_of?: string | null;
  /// The newest `/context` breakdown from this agent's session file, and when
  /// the harness took it. See Rust `LoadedTranscript::last_context_report`.
  last_context_report?: ContextReport | null;
  last_context_report_at?: string | null;
  warnings: ParseWarning[];
  load_error?: string | null;
};

export type ProjectConversation = {
  items: ConversationItem[];
  agents: AgentConversationMeta[];
};

// Mirror of Rust `SessionFingerprint` / `AgentSessionFingerprint`
// (`desktop/src-tauri/src/commands.rs`). The staleness-refresh gate: a cheap per-agent
// stat (no parse) the frontend diffs against the value stored at last hydration
// to decide whether to re-read a session file the user may have continued in the
// harness's own TUI.
export type SessionFingerprint = {
  source_path: string;
  // ISO-8601 instant of the file's last modification.
  modified_at: string;
  byte_len: number;
};

export type AgentSessionFingerprint = {
  agent_id: AgentId;
  // Whether this agent's harness may be refreshed at all (the live-matched
  // capability). The frontend only acts on a changed fingerprint when true.
  refresh_capable: boolean;
  // Absent when refresh is unsupported (not statted) or no session file exists.
  fingerprint?: SessionFingerprint | null;
};

export type DirectoryInfo = {
  path: string;
  has_switchboard: boolean;
  projects: ProjectSummary[];
};

export const HEARTBEAT_TIMEOUT_MS = 60_000;
// Heartbeat re-arms on any per-turn sign of life for the tracked turn:
// `content_chunk`, `liveness`, `tool_started`, `tool_completed`, and the task
// events. 1 minute of
// total silence across all of these is the "stream is silent" threshold (kept
// short because the indicator is harmless and the user can always cancel).
// `liveness` and tool events are load-bearing: a long redacted thinking block
// emits only `liveness` (Claude Opus 4.8's redacted thinking deltas) and a
// streaming tool input emits only `liveness` (input_json_delta), while a long
// shell command (build, test run) emits no events between `tool_started` and
// `tool_completed`. On
// expiry the turn is NOT failed — it is marked transiently quiet (see
// `AgentRuntime.quiet_since`), because a silent-but-alive turn still holds the
// backend busy-lock. The threshold is therefore "when to surface the silence,"
// not "when to fail." The footer counts up from the quiet onset once crossed.
// Agent-scoped events (`session_meta`, `rate_limit_event`) intentionally do NOT
// re-arm — they're not turn-anchored and can flow at any time without
// indicating turn progress.

// ── Prompt providers (MCP server management — system-design §6) ───────────────
// Mirror the Rust `#[serde(tag = "state", rename_all = "snake_case")]` shape.
export type ProviderStatus =
  | { state: "ok"; prompt_count: number }
  | { state: "errored"; message: string }
  | { state: "store_unavailable" }
  | { state: "needs_auth" }
  | { state: "unknown" };

// Mirror of Rust `AgentAccessStatus` (`desktop/src-tauri/src/mcp/mod.rs`):
// the MCP server other agents connect to, as Settings shows it.
export type AgentAccessStatus = {
  /// The user's setting: on means the app listens whenever it runs.
  enabled: boolean;
  port: number;
  /// Listening right now.
  listening: boolean;
  /// Why it is on but not listening (the port is taken).
  error: string | null;
  /// The token clients present; null until agent access is first turned on.
  token: string | null;
  /// The URL clients connect to.
  url: string;
};

// Mirrors the Rust `McpAuth` (`#[serde(tag = "type", rename_all =
// "snake_case")]`, `#[non_exhaustive]`). `scopes` is the optional per-provider
// override of the scopes requested at sign-in; absent means "resolve from the
// server's own metadata".
export type McpAuth = { type: "bearer" } | { type: "oauth"; scopes?: string[] | null };

export type McpProviderInfo = {
  name: string;
  url: string;
  /// Whether a *token* is stored — the pasted bearer, or (OAuth) signed-in
  /// tokens. Never registration presence: a signed-out OAuth provider must
  /// not render as credentialed.
  has_token: boolean;
  auth: McpAuth;
  status: ProviderStatus;
};

// A prompt as listed from the cache. Mirrors the Rust `Prompt`. `provider` is
// the prefix it resolves under (`local` or an MCP provider's name); `arguments`
// are the declared template variables the composer renders as inputs.
export type PromptArgument = {
  name: string;
  description: string | null;
  required: boolean;
};

export type Prompt = {
  provider: string;
  name: string;
  // Human-friendly display name (MCP `title`); `name` is the slug identifier.
  // Null for local prompts and servers that omit it — the UI falls back to `name`.
  title: string | null;
  description: string | null;
  arguments: PromptArgument[];
  tags: string[];
};

export type SavedPromptResolution =
  | { state: "available"; prompt: Prompt; generation: number }
  | { state: "confirmed_missing"; generation: number }
  | { state: "temporarily_unavailable"; generation: number }
  | { state: "not_configured"; generation: number };

// The typed outcome of `render_prompt` (mirrors the Rust `RenderPromptOutcome`,
// `#[serde(tag = "kind", rename_all = "snake_case")]`, `#[non_exhaustive]`).
// `needs_sign_in` crosses as data rather than an error string because the
// composer *acts* on it — launching the provider's browser sign-in and
// retrying — instead of displaying it. Callers must degrade gracefully on
// unknown kinds.
export type RenderPromptOutcome =
  | { kind: "rendered"; text: string }
  | { kind: "needs_sign_in"; provider: string };

// The raw, unrendered template body returned by `get_prompt_source` — for a
// read-only preview. Available for `builtin`/`local` prompts; `get_prompt_source`
// returns null for an MCP provider (no un-rendered source over the protocol).
export type PromptSource = {
  text: string;
};

// ── Workflows (system-design §7) ──────────────────────────────────────────────
// Mirror the Rust types in `desktop/src-tauri/src/workflow_commands.rs`.

// One declared workflow input as the invocation form renders it. `ty` is the
// base type; `text?` is `ty: "text"` with `optional: true`. List inputs
// (`[agent]`/`[text]`) are `agent_list`/`text_list`. There is no prompt type — a
// step's prompt is hardcoded; its arguments are auto-derived (see DerivedArgInfo).
export type WorkflowInputType = "agent" | "agent_list" | "text" | "text_list";

export type WorkflowInputInfo = {
  name: string;
  ty: WorkflowInputType;
  optional: boolean;
  description: string | null;
};

// A workflow as the menu/list shows it: parsed metadata OR a parse error, plus
// the read-only/built-in flag and the up-front `invocable` flag (false when it
// uses a not-yet-runnable step — `pause_for_user`/`for_each`).
export type WorkflowListing = {
  name: string;
  is_builtin: boolean;
  description: string | null;
  inputs: WorkflowInputInfo[];
  invocable: boolean;
  parse_error: string | null;
};

// A user-fillable prompt argument auto-derived from a workflow's hardcoded
// prompt(s) — surfaced as a form field alongside the declared inputs. `prompts`
// lists the hardcoded prompt id(s) it feeds (more than one when two prompts share
// a same-named argument).
export type DerivedArgInfo = {
  name: string;
  required: boolean;
  description: string | null;
  prompts: string[];
};

// A binding/collision problem that blocks invocation (drift between a workflow
// and its hardcoded prompt). `argument` is empty when the whole prompt id is the
// problem (malformed).
export type BindingIssue = {
  prompt: string;
  argument: string;
  reason: string;
};

export type AvailabilityIssueKind =
  | "needs_auth"
  | "not_configured"
  | "missing_prompt"
  | "store_unavailable"
  | "provider_error"
  | "unknown";

export type AvailabilityIssue = {
  prompt: string;
  provider: string;
  kind: AvailabilityIssueKind;
  message: string | null;
};

// Whether a picked workflow's hardcoded prompts are runnable as-is.
//  - `ok`: every prompt resolved, every binding valid.
//  - `incompatible`: a prompt drifted (invalid binding / malformed id / disallowed
//    collision) — blocks Run with the listed issues.
//  - `unresolved`: internal pre-sync classification retained on the wire for
//    additive compatibility; the fresh command normally settles it before reply.
//  - `unavailable`: an on-demand sync settled without resolving the prompt; issues
//    explain whether the provider failed, needs sign-in, or lacks the prompt.
export type FormCompatibility =
  | { state: "ok" }
  | { state: "incompatible"; issues: BindingIssue[] }
  | { state: "unresolved"; prompts: string[] }
  | { state: "unavailable"; issues: AvailabilityIssue[] };

// The complete invocation form for a picked workflow: declared inputs plus the
// auto-derived user-fillable prompt-argument fields, plus a compatibility verdict.
// Resolved per-pick via `describe_workflow_form` (not in `list_workflows`).
// A declared recipient reference for a step. `literal` is a hardcoded agent name;
// `slot` is an `agent`/`[agent]` input the user binds — the composer preview
// resolves a slot against the form's bindings live, and a live run carries
// recipients already resolved to `literal`s.
export type RecipientRef = { kind: "literal"; name: string } | { kind: "slot"; input: string };

// What a step is, so the progress view can group a `send` with the `wait` that
// synchronizes it. Both wait variants are `"wait"`. The reducer's default branch
// degrades gracefully on a kind a newer build added but this one doesn't know
// (Rust `#[non_exhaustive]`) — such a step renders as its own honest row.
export type WorkflowStepKind = "send" | "wait" | "pause" | "for_each";

// The prompt a `send` step runs, surfaced as a "which prompt" chip: a named
// prompt (`builtin:code-review`) or inline text. `null` on a step that runs no
// prompt (a wait/pause, or a pure-forward send). Inline carries its raw template
// text (placeholders intact) so the preview shows it without a provider lookup.
export type StepPrompt = { kind: "named"; id: string } | { kind: "inline"; text: string };

// One step as the progress/preview views render it. `recipients` are declared
// (slots unresolved) on a `WorkflowFormDescriptor`, and resolved to concrete
// agent names on a live `WorkflowRunInfo`.
export type WorkflowStepInfo = {
  kind: WorkflowStepKind;
  label: string;
  // One-line explanation, rendered as a sub-line under the label.
  description: string | null;
  // The prompt this step runs, shown as a chip; `null` when the step runs none.
  prompt: StepPrompt | null;
  recipients: RecipientRef[];
  feeds_from: RecipientRef[];
};

export type WorkflowFormDescriptor = {
  name: string;
  description: string | null;
  is_builtin: boolean;
  invocable: boolean;
  inputs: WorkflowInputInfo[];
  derived_args: DerivedArgInfo[];
  compatibility: FormCompatibility;
  // Declared steps for the composer preview (slots unresolved).
  steps: WorkflowStepInfo[];
};

// A run as the indicator shows it (from `list_workflow_runs`). `status` is
// `running` (live), `failed` (retained terminal), or `interrupted` (no terminal,
// not live). `step` is the zero-based current/failing step.
export type WorkflowRunStatus = "running" | "failed" | "interrupted";

export type WorkflowRunInfo = {
  run_id: string;
  workflow: string;
  step: number;
  total: number;
  status: WorkflowRunStatus;
  reason: string | null;
  // Per-step display info: resolved recipients for a live run, declared for a
  // disk-sourced failed/interrupted run. May be empty for a legacy run file.
  steps: WorkflowStepInfo[];
};

// The `workflow:<project-id>` channel payload. `status` is `running` while live,
// or a terminal (`complete`/`cancelled`/`failed`). Carries no agent output text.
export type WorkflowProgressStatus = "running" | "complete" | "cancelled" | "failed";

export type WorkflowProgressPayload = {
  run_id: string;
  workflow: string;
  step: number;
  total: number;
  status: WorkflowProgressStatus;
  reason: string | null;
  // The step's label, its agents as the engine resolved them, and the send a
  // send step made, for readers outside the window.
  label?: string | null;
  recipients?: { agent_id: string; name: string; dispatched?: boolean }[];
  send_id?: string | null;
};

// An input value supplied at invocation. A scalar (agent/prompt_id/text) is a
// bare string; a list (`[agent]`/`[text]`) is a string array — matching the
// untagged Rust `InputValue`.
export type WorkflowInputValue = string | string[];

// Mirror of Rust `UpdateState` (`desktop/src-tauri/src/update.rs`). The Rust
// enum is `#[non_exhaustive]`, so a reader treats an unknown `type` as a state
// that shows no Update button.
export type UpdateState =
  | { type: "unavailable" }
  | { type: "idle"; last_checked: string | null }
  | { type: "checking" }
  | { type: "downloading"; version: string }
  | { type: "failed"; stage: "check" | "download"; message: string }
  | { type: "ready"; version: string; install_error: string | null }
  | { type: "installing"; version: string }
  | { type: "reinstall_needed"; message: string };

/// The `update_state_changed` event. A higher `seq` is a later state.
export type UpdateEvent = { seq: number; state: UpdateState };

/// The `get_update_state` reply.
export type UpdateSnapshot = UpdateEvent & { running_version: string };

/// Why `install_update` did not install, from Rust `InstallError`.
export type UpdateInstallErrorKind = "active_work" | "not_ready" | "install_failed";
