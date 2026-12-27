<script lang="ts">
  import { tick, untrack } from "svelte";
  import type { Attachment } from "svelte/attachments";
  import type { AgentRecord, ConversationItem, ProjectId } from "$lib/types";
  import { HEARTBEAT_TIMEOUT_MS } from "$lib/types";
  import { cn, formatDuration, isIsoTimestampAfter } from "$lib/utils";
  import { WORKFLOW_AUTHORING_GUIDE_URL } from "$lib/workflowAuthoring";
  import { createPinTracker, type SampleSource, type ScrollGeometry } from "$lib/scrollPin";
  import {
    attachPointerProbe,
    debugInput,
    debugEvent,
    debugNote,
    debugSample,
    debugTransition,
    debugWrite,
    type PinScope,
  } from "$lib/scrollPinDebug";
  import {
    ChevronRight,
    Columns2,
    CornerUpRight,
    MessagesSquare,
    Pin,
    Send,
    SquareSlash,
    TriangleAlert,
    Workflow,
  } from "@lucide/svelte";
  import ExpandCollapseIcon from "$lib/components/ui/ExpandCollapseIcon.svelte";
  import {
    cancelSend,
    getLocalSend,
    getTranscriptRevision,
    retryAgentSubscription,
    runtimes,
    transcripts,
    type OpenTask,
    type Turn,
  } from "$lib/state/index.svelte";
  import {
    agentsByProject,
    historyRetryBlock,
    isAwaitingForkHistory,
    projectHistoryRetryBlock,
    retryAgentHistory,
  } from "$lib/state/workspace.svelte";
  import {
    answerItemsOf,
    answerTextOf,
    buildUnifiedRows,
    copyTextOf,
    EXPANDED_RECENT_SENDS,
    groupRenderBlocks,
    INITIAL_WINDOW,
    lastAnswerItemsOf,
    lastAnswerTextOf,
    type QueuedCompaction,
    recentSendsStartIndex,
    REVEAL_BATCH,
    type RenderBlock,
    type UnifiedRow,
  } from "$lib/state/unified";
  import {
    FORWARD_SENTINEL,
    heldForwardsFor,
    type HeldForward,
    forwardSourceLabel,
  } from "$lib/state/heldForwards.svelte";
  import { cancelForward, openExternalUrl } from "$lib/api";
  import { agentCopy } from "$lib/agentCopy.svelte";
  import { shortcut } from "$lib/platform";
  import { HARNESS_COLOR } from "$lib/harnessDisplay";
  import { modelLabel } from "$lib/agentSelection";
  import Badge from "$lib/components/ui/Badge.svelte";
  import AgentMessageBody from "$lib/components/AgentMessageBody.svelte";
  import FindingsCard from "$lib/components/FindingsCard.svelte";
  import { isDeliveredReview } from "$lib/findings";
  import CompactionMarker from "$lib/components/CompactionMarker.svelte";
  import CompactionTurn from "$lib/components/CompactionTurn.svelte";
  import HarnessIcon from "$lib/components/ui/HarnessIcon.svelte";
  import Markdown from "$lib/components/ui/Markdown.svelte";
  import CopyButton from "$lib/components/ui/CopyButton.svelte";
  import LoadingDots from "$lib/components/ui/LoadingDots.svelte";
  import Spinner from "$lib/components/ui/Spinner.svelte";
  import StatusChip from "$lib/components/ui/StatusChip.svelte";
  import StopIcon from "$lib/components/ui/StopIcon.svelte";
  import UserMessageBody from "$lib/components/UserMessageBody.svelte";
  import { compactionRecap } from "$lib/compaction";
  import { inheritedHistoryNotice } from "$lib/inheritedHistory";
  import { consumeJump, jumpRequest } from "$lib/state/transcriptJump.svelte";
  import ErrorDetailsDialog from "$lib/components/ui/ErrorDetailsDialog.svelte";
  import Button from "$lib/components/ui/Button.svelte";
  import Tooltip from "$lib/components/ui/Tooltip.svelte";
  import { SUPPLEMENTAL_TOOLTIP_DELAY } from "$lib/components/ui/tooltip";
  import {
    isCompact,
    setManyOverrides,
    stateFor,
    toggleKey,
  } from "$lib/state/transcriptPreview.svelte";
  import {
    messageIdentityForRow,
    type MessageIdentity,
    type PinnableMessageIdentity,
  } from "$lib/messageIdentity";
  import {
    identityPinnedBy,
    isMessagePinned,
    loadMessagePins,
    pinsFor,
    pinsLoaded,
    pinsUnavailableReason,
    toggleMessagePin,
  } from "$lib/state/messagePins.svelte";

  type AgentTurn = Extract<Turn, { role: "agent" }>;
  type NonUserRow = Exclude<UnifiedRow, { kind: "user" }>;
  type MarkerRow = Extract<UnifiedRow, { kind: "system_marker" }>;

  /// What a marker row's hover copy button copies, and its label. A marker kind
  /// with nothing worth copying gets an empty string, which hides the button.
  function markerCopy(marker: MarkerRow["marker"]): { copyable: string; label: string } {
    switch (marker.marker_kind) {
      case "compaction":
        return { copyable: compactionRecap(marker.summary) ?? "", label: "Copy summary" };
      case "slash_command":
        return { copyable: marker.command, label: "Copy command" };
      case "inherited_history_unavailable": {
        const notice = inheritedHistoryNotice(marker.reason);
        const session = marker.rollout_id ? ` Codex session ${marker.rollout_id}` : "";
        return { copyable: `${notice.title}. ${notice.detail}${session}`, label: "Copy notice" };
      }
      default:
        return { copyable: "", label: "Copy" };
    }
  }

  /// `agents` is the active project's roster (for attribution + flattening
  /// their per-agent transcripts). `overlay` is the project's hydrated
  /// journal items (user messages + outcome markers). `loadStatus` drives the
  /// first-activation loading indicator and the project-load-failed state.
  let {
    projectId,
    agents,
    overlay = [],
    loadStatus = "complete",
    loadError,
    onRetryLoad,
    showOnboarding = false,
    paneId,
  }: {
    /// The active project. Compact-transcript state and per-unit overrides are
    /// read/written keyed by this id, so the component never reaches into the
    /// workspace selection itself.
    projectId: ProjectId;
    agents: AgentRecord[];
    overlay?: ConversationItem[];
    loadStatus?: "pending" | "loading" | "complete" | "failed";
    /// Verbatim error when `loadStatus === "failed"` (the whole-project
    /// conversation load rejected). Drives the Details affordance on the
    /// project-load-failed block.
    loadError?: string;
    /// Re-attempt the project conversation load. Supplied by the parent (which
    /// owns the project id). Absent → no Retry button rendered.
    onRetryLoad?: () => void;
    /// Render the full orientation block (how sends, recipients, fan-out, and
    /// Forward work) in the no-messages empty state instead of the one-line
    /// placeholder. The host enables this only for the un-split default view —
    /// one pane holding the whole roster — so the block appears exactly once
    /// per blank project, never repeated in every split pane.
    /// The block also holds the only in-project warning that agents run without
    /// approval prompts, so any state that suppresses it hides that warning too.
    showOnboarding?: boolean;
    /// The hosting pane's id — the address navigator jump requests are sent to
    /// (`transcriptJump.svelte.ts`). Absent → this instance ignores jumps.
    paneId?: string;
  } = $props();
  const uid = $props.id();
  const approvalWarningTitleId = `${uid}-approval-warning-title`;

  $effect(() => {
    void loadMessagePins(projectId);
  });

  /// Roster agents whose *own* history failed to load (the per-agent
  /// `hydration_error`), independent of the whole-project load. Surfaced as
  /// pinned transcript-region chrome — not interleaved turns — because a failed
  /// agent contributes no turns to anchor against, and "silently missing
  /// history" is the exact trust gap this surface closes.
  const failedAgents = $derived(agents.filter((a) => runtimes[a.id]?.hydration_error != null));

  /// Agents whose event subscription failed. They exist and are durable — the
  /// backend committed them before the frontend ever subscribed — but nothing
  /// they say will arrive until the subscription is retried, so a silent agent
  /// would otherwise look broken for no stated reason.
  const unsubscribedAgents = $derived(agents.filter((a) => runtimes[a.id]?.listener_error != null));

  /// Forked agents whose inherited history hasn't arrived yet — a branch only
  /// materializes as a turn, so between the fork-send and that turn's terminal
  /// the pane shows the new message and its reply with nothing above them.
  /// Without a cue, that reads as an empty conversation — and the history
  /// appearing later reads as a glitch rather than as designed behavior.
  ///
  /// **Signal is the refresh lifecycle, not the transcript's shape.** Counting
  /// turns cannot answer this: a send appends its own user turn immediately and
  /// `turn_start` appends the agent turn, so any "few turns yet" threshold clears
  /// within a second of the fork-send — during the very interval this explains.
  /// Timestamps can't either, since project hydration routes only *agent* turns
  /// into a per-agent slice (imported prompts live in the project overlay), so a
  /// branch inherited from a parent whose first turn was cancelled before any
  /// reply contributes no slice turn at all and the cue would never clear.
  /// `isAwaitingForkHistory` tracks the load itself, so it is true for exactly
  /// as long as the history is actually missing — including across a failed
  /// first turn, which re-arms rather than resolves.
  const branchingAgents = $derived(agents.filter((a) => isAwaitingForkHistory(a.id)));

  /// The parent an agent branched from, matched by the session it forked from.
  ///
  /// Scoped to the **project roster**, not the `agents` prop: that prop is this
  /// pane's members, and forking deliberately places the branch in its own pane,
  /// so a pane-scoped search would never find the parent and every banner would
  /// fall to the unnamed arm. `undefined` means the parent really is gone.
  function branchSource(agent: AgentRecord): AgentRecord | undefined {
    return (agentsByProject[projectId] ?? []).find(
      (candidate) =>
        candidate.id !== agent.id &&
        candidate.session_locator != null &&
        "uuid" in candidate.session_locator &&
        candidate.session_locator.uuid === agent.forked_from_session,
    );
  }

  /// Verbatim-error dialog state, shared by the project-load and per-agent
  /// failure affordances. The failure itself lives on agent/project state; this
  /// only holds which message is currently being shown.
  let detailsOpen = $state(false);
  let detailsTitle = $state("");
  let detailsMessage = $state("");
  let detailsText = $state("");

  function openDetails(title: string, message: string, details: string): void {
    detailsTitle = title;
    detailsMessage = message;
    detailsText = details;
    detailsOpen = true;
  }

  const agentById = $derived.by(() => {
    const map: Record<string, AgentRecord> = {};
    for (const a of agents) map[a.id] = a;
    return map;
  });

  const rows = $derived.by(() => {
    const turns: Turn[] = [];
    for (const agent of agents) {
      const slice = transcripts[agent.id] ?? [];
      for (const turn of slice) turns.push(turn);
    }
    // Filter to the live roster so a removed agent leaves no orphan column
    // (the journal overlay retains its original recipient set).
    const knownAgentIds = new Set(agents.map((a) => a.id));
    return buildUnifiedRows(turns, overlay, knownAgentIds, queuedCompactions);
  });

  /// Compactions accepted but not yet started, read off the agents'
  /// pending-send lists. Unlike a queued send — which renders as an affordance
  /// under the prompt the user typed — a queued compaction has no prompt, so it
  /// enters the row stream as its own row and needs `queued_at` to sit in the
  /// right place. Cancel-requested entries are excluded, as they are for sends:
  /// the row is going away.
  const queuedCompactions = $derived.by(() => {
    const queued: QueuedCompaction[] = [];
    for (const agent of agents) {
      for (const p of runtimes[agent.id]?.pending_sends ?? []) {
        if (p.kind !== "compaction" || p.cancel_requested || p.queued_at === undefined) continue;
        queued.push({ agent_id: agent.id, send_id: p.send_id, queued_at: p.queued_at });
      }
    }
    return queued;
  });

  /// Group the flat rows into render blocks: standalone rows, plus one block per
  /// fan-out whose responses lay out as per-recipient columns.
  const blocks = $derived.by(() =>
    groupRenderBlocks(
      rows,
      agents.map((a) => a.id),
    ),
  );

  /// Render-windowing: mount only a tail window of `blocks`, so opening a long
  /// transcript doesn't pay the full markdown-render cost up front. That cost is
  /// the bottleneck — building the rows/blocks is single-digit ms, but mounting
  /// every block and running its `renderMarkdown` (marked + Prism + DOMPurify per
  /// segment) is ~1s on a long history. Off-window blocks stay in memory but
  /// unmounted, so their Markdown never parses until they're revealed.
  ///
  /// The window is a top-cursor index, deliberately NOT a fixed-size tail: a tail
  /// count would unmount the oldest visible block on every append — re-parsing
  /// markdown and disturbing scroll for an unrelated new turn. The cursor only
  /// decreases (upward reveal) or holds, so appended turns always render and
  /// nothing already visible is unmounted. `INITIAL_WINDOW` is a tuning knob, not
  /// a contract; block count is a loose proxy for the real cost driver (render
  /// *items* — one agent block can hold dozens, a compact user row one), so it's
  /// sized generously to cover a viewport plus scroll buffer.
  ///
  /// Known limitation: select-all (and any future find-in-page) reaches only
  /// mounted blocks — unmounted history isn't in the DOM until scrolled to. A
  /// deliberate tradeoff for the load-time win. `INITIAL_WINDOW` / `REVEAL_BATCH`
  /// live in `$lib/state/unified` so the component and the browser-test bound
  /// share one definition.
  function blockKey(block: RenderBlock): string {
    return block.kind === "fanout" ? block.key : block.row.key;
  }

  /// Conversation identity: a change means the block list was restructured *under*
  /// the cursor and the window must re-pin to the tail. Three axes, each a
  /// distinct restructuring (a pure tail append changes none of them, so it must
  /// NOT reseed):
  /// - **project switch** — a wholly different conversation;
  /// - **visible-agent change** — a pane hides/shows an agent on the *same*
  ///   persistent component (keyed by pane id, not roster); without it a stale
  ///   high cursor slices the shorter array to empty. Order matters (it drives
  ///   row grouping / fan-out column order);
  /// - **oldest-block change** — a front insertion such as a late retry-hydration
  ///   (incl. the single-failed-agent case: empty at first `complete`, fills on
  ///   retry). The oldest key is stable across appends/streaming (both touch the
  ///   tail), so an ordinary new turn holds the cursor.
  /// NUL (`\u0000`) joins the identity axes: it can't occur in a UUID or a
  /// block key, so distinct axis values can't collide into one string. Spelled
  /// as an escape, not a raw byte, so the delimiter stays visible in source.
  const windowIdentity = $derived(
    [
      projectId,
      agents.map((a) => a.id).join(","),
      blocks.length > 0 ? blockKey(blocks[0]!) : "",
    ].join("\u0000"),
  );

  /// The window must be applied **in the derived**, not set from an `$effect`:
  /// an effect runs *after* the render it would correct, so the first paint with
  /// a freshly-loaded transcript would transiently mount — and markdown-parse —
  /// every block before the effect bounded it. So `firstVisibleIndex` derives a
  /// tail-bounded fallback for any not-yet-frozen identity, and the effect below
  /// only *freezes* that fallback into an absolute `cursor` (so later appends grow
  /// the window instead of sliding it, which would churn the oldest visible
  /// block). Until frozen — or while a stale cursor belongs to a since-changed
  /// identity — the fallback bounds the window, so the first render is never the
  /// whole transcript. The fallback also covers the loading phase (stale content
  /// from a re-open can't mount unbounded).
  let cursor = $state<number | null>(null);
  let frozenIdentity = $state<string | null>(null);
  const firstVisibleIndex = $derived(
    cursor !== null && windowIdentity === frozenIdentity
      ? cursor
      : Math.max(0, blocks.length - INITIAL_WINDOW),
  );
  const visibleBlocks = $derived(blocks.slice(firstVisibleIndex));

  $effect(() => {
    if (loadStatus === "complete" && windowIdentity !== frozenIdentity) {
      debugEvent(
        "outer",
        "window re-pin",
        () =>
          `pane=${paneId ?? "-"} cursor ${untrack(() => cursor) ?? "null"} -> ${Math.max(0, blocks.length - INITIAL_WINDOW)} blocks=${blocks.length} identity ${frozenIdentity === null ? "unset" : "changed"}`,
      );
      cursor = Math.max(0, blocks.length - INITIAL_WINDOW);
      frozenIdentity = windowIdentity;
    }
  });

  /// Held forwards whose recipients fall in *this* transcript's agents, paired
  /// with that pane-local recipient subset. A held "waiting…" row belongs to the
  /// pane(s) that will receive the forward — exactly like a queued send shows in
  /// its recipient's column — not in every pane (which is also why a recipient in
  /// another pane would resolve to "unknown" here). With a single pane this is
  /// the whole roster, so every held forward renders once.
  const heldForwardsHere = $derived.by(() => {
    const ids = new Set(agents.map((a) => a.id));
    return heldForwardsFor(projectId)
      .map((held) => ({ held, recipients: held.recipients.filter((r) => ids.has(r)) }))
      .filter((entry) => entry.recipients.length > 0);
  });

  /// Whether compact mode is on for the active project.
  const compactEnabled = $derived(stateFor(projectId).enabled);

  /// A still-live response: genuinely streaming, not yet closed. These use the
  /// live-streaming cap, never the completed-preview compaction. A streaming-on-disk
  /// turn an outcome marker has closed (a dangling/cancelled-mid turn) is *not*
  /// live — it's terminal and collapses like any other response.
  function isLiveStreaming(turn: AgentTurn): boolean {
    return turn.status === "streaming" && !hasOutcomeFor(turn);
  }

  /// Whether an agent response can be collapsed: any terminal turn that has
  /// content — complete, failed, cancelled, or a dangling streaming-on-disk turn
  /// closed by an outcome marker. Only genuinely-live streaming and empty turns
  /// are excluded, so every real response in the stream collapses uniformly.
  function isCollapsibleResponse(turn: AgentTurn): boolean {
    return !isLiveStreaming(turn) && turn.items.length > 0;
  }

  /// Whether a fan-out column is a collapsible terminal response (its latest
  /// state is terminal and it has rendered content).
  function isCollapsibleColumn(colRows: NonUserRow[]): boolean {
    const state = columnState(colRows);
    if (state === "queued" || state === "streaming") return false;
    return colRows.some((r) => r.kind === "agent" && r.turn.items.length > 0);
  }

  function userPreviewKey(rowKey: string): string {
    return `user:${rowKey}`;
  }

  function agentPreviewKey(turnId: string): string {
    return `agent:${turnId}`;
  }

  function fanoutPreviewKey(sendId: string, agentId: string): string {
    return `fanout:${sendId}:${agentId}`;
  }

  /// The render key for a turn — matches the key its render site uses, so
  /// `expandedByDefaultKeys` membership lines up there. A turn whose send fans out
  /// renders as a column (`fanout:…`); otherwise a standalone row. The render
  /// sites rely on the grouping invariant that a standalone row cannot also
  /// belong to a fan-out block for the same send.
  function previewKeyForTurn(turn: AgentTurn): string {
    if (
      turn.send_id !== undefined &&
      blocks.some((b) => b.kind === "fanout" && b.send_id === turn.send_id)
    ) {
      return fanoutPreviewKey(turn.send_id, turn.agent_id);
    }
    return agentPreviewKey(turn.turn_id);
  }

  /// Preview keys that render expanded by default when compact, instead of the
  /// height-clipped preview:
  /// - every user message and response in the recent-sends range (the last
  ///   `EXPANDED_RECENT_SENDS` sends), so the previous exchanges stay readable
  ///   without an expand click;
  /// - each agent's most-recent collapsible response, wherever it sits. Per
  ///   agent and by recency (`ended_at ?? started_at`), so an agent's latest
  ///   reply keeps this treatment even when it falls outside the recent range or
  ///   other agents' replies sit below it;
  /// - every pinned message — pinning marks it worth keeping open. Unpinning
  ///   returns it to the rules above.
  ///
  /// This is what the rules say *now*; `expandedByDefaultKeys` is what renders.
  const computedExpandedKeys = $derived.by(() => {
    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const keys = new Set<string>();
    for (const block of blocks.slice(recentSendsStartIndex(blocks, EXPANDED_RECENT_SENDS))) {
      if (block.kind === "fanout") {
        keys.add(userPreviewKey(block.user.key));
        for (const col of block.columns) keys.add(fanoutPreviewKey(block.send_id, col.agent_id));
      } else if (block.row.kind === "user") {
        keys.add(userPreviewKey(block.row.key));
      } else if (block.row.kind === "agent") {
        keys.add(agentPreviewKey(block.row.turn.turn_id));
      }
    }
    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const latestPerAgent = new Map<string, { at: string; key: string }>();
    for (const row of rows) {
      if (row.kind !== "agent" || !isCollapsibleResponse(row.turn)) continue;
      const turn = row.turn;
      const at = turn.ended_at ?? turn.started_at;
      const prev = latestPerAgent.get(turn.agent_id);
      if (prev === undefined || isIsoTimestampAfter(at, prev.at)) {
        latestPerAgent.set(turn.agent_id, { at, key: previewKeyForTurn(turn) });
      }
    }
    for (const v of latestPerAgent.values()) keys.add(v.key);
    const pinKeys = new Set(pinsFor(projectId).map((pin) => pin.key));
    if (pinKeys.size > 0) {
      for (const block of blocks) {
        if (block.kind === "fanout") {
          if (isMessagePinnedIn(messageIdentityForRow(block.user), pinKeys)) {
            keys.add(userPreviewKey(block.user.key));
          }
          for (const col of block.columns) {
            if (isMessagePinnedIn(columnMessageIdentity(col.rows), pinKeys)) {
              keys.add(fanoutPreviewKey(block.send_id, col.agent_id));
            }
          }
        } else if (block.row.kind === "user") {
          if (isMessagePinnedIn(messageIdentityForRow(block.row), pinKeys)) {
            keys.add(userPreviewKey(block.row.key));
          }
        } else if (block.row.kind === "agent") {
          const harness = agentById[block.row.turn.agent_id]?.harness;
          if (isMessagePinnedIn(messageIdentityForRow(block.row, harness), pinKeys)) {
            keys.add(agentPreviewKey(block.row.turn.turn_id));
          }
        }
      }
    }
    return keys;
  });

  /// Pinned to the Pins sidebar — not the scroll sense of "pinned" (following
  /// the bottom) that `outerPin` tracks.
  function isMessagePinnedIn(identity: MessageIdentity | undefined, pinKeys: Set<string>): boolean {
    return identity?.kind === "pinnable" && identityPinnedBy(identity, (key) => pinKeys.has(key));
  }

  /// Keys held expanded so nothing collapses under a reader scrolled up: a send
  /// starting (a queued message, a workflow step) or a reply finishing moves the
  /// rules, and a block collapsing mid-read would take the text being read with
  /// it. While scrolled up this only grows — every key the rules expand joins it,
  /// so a reply that arrives meanwhile is protected too. Back at the bottom it
  /// resets to the rules, and the owed collapses happen off-screen above — which
  /// is also when an unpinned message returns to them, never under the unpin
  /// click. Maintained by `growRetainedExpanded` / `resetRetainedExpanded`,
  /// declared after the scroll tracker (`outerPin`) they read.
  let retainedExpandedKeys = $state<Set<string>>(new Set());

  const expandedByDefaultKeys = $derived.by(() => {
    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const keys = new Set(computedExpandedKeys);
    for (const key of retainedExpandedKeys) keys.add(key);
    return keys;
  });

  function defaultCompactFor(key: string): boolean {
    return compactEnabled && !expandedByDefaultKeys.has(key);
  }

  // No `content-visibility` containment on transcript blocks: render-windowing
  // (above) bounds the mounted set, so the off-screen-layout cost containment
  // existed to cut is already small by default. Keeping it actively broke the
  // upward reveal — off-screen blocks sit at size *estimates*, which flip to real
  // heights mid-correction and shift the reading position ~a block. With real
  // heights the existing `reanchor` holds a top-prepend exactly, so windowing
  // owns mounted-set size and scroll-anchoring owns position stability, with no
  // estimate machinery between them. Residual: a user who reveals deep history
  // grows the mounted set, so a forced full relayout scales with it (~3 ms at ~50
  // mounted blocks, ~18 ms once ~300 are revealed — measured in WebKit when 50
  // was the default window; the initial window is now 20, so cold open sits well
  // below the ~50 point). Past there, the answer is a true
  // sliding-window/virtualization follow-up, not CSS containment estimates.

  /// Height cap for a clipped preview, in rem. The single source for the clip, its
  /// fade, and `measureUnclipped` — applied as inline style rather than a
  /// Tailwind class so a computed value can drive it.
  const PREVIEW_CAP_REM = 14;

  /// The cap, always applied while compact — it is what creates the overflow the
  /// fade reports on — plus a bottom fade applied **only when the content
  /// actually exceeds the cap**. The fade means "there is more below"; a message
  /// between the gradient's first stop (half the cap) and the cap is entirely
  /// visible, so fading its last lines promised hidden text that did not exist —
  /// and, because the same measurement decides the expand toggle, it faded with
  /// no way to expand. A mask has no layout effect, so switching it off cannot
  /// disturb the measurement that switched it off. Absolute stops line the
  /// gradient up with the cap rather than the message's own height; the
  /// `-webkit-` mask is explicit because the app runs in WebKit (Tauri/macOS).
  function previewClipStyle(key: string): string {
    const cap = `max-height: ${PREVIEW_CAP_REM}rem;`;
    if (clipOverflow[key] !== true) return cap;
    const fade = `linear-gradient(to bottom, black ${PREVIEW_CAP_REM / 2}rem, transparent ${PREVIEW_CAP_REM}rem)`;
    return `${cap} mask-image: ${fade}; -webkit-mask-image: ${fade};`;
  }

  /// Whether each unit's content exceeds the cap, keyed by preview key —
  /// measured from the DOM, clipped (`measureClip`) while compact and unclipped
  /// (`measureUnclipped`) while expanded. A toggle is only worth showing when
  /// collapsing differs from expanding; for height that means the text overflows.
  /// jsdom has no layout (stays false there), so the data-derived hidden-content
  /// check below drives toggles in tests.
  ///
  /// **Entries are deliberately NOT deleted on `destroy`.** Collapsing or
  /// expanding swaps one measurer for the other, and the new one first reports a
  /// frame later. The kept entry holds the toggle mounted through that frame;
  /// deleting it would read back `undefined → false`, unmount the toggle under
  /// the click, and break the clicked-control hold that keeps it in place. The
  /// two measurements only disagree when data is hidden, where the toggle shows
  /// anyway. Growth is one boolean per distinct message — negligible. One
  /// observer per mounted unit is fine pre-virtualization (observers ≈ mounted
  /// messages); revisit with a shared observer if virtualization or very long
  /// transcripts land.
  let clipOverflow = $state<Record<string, boolean>>({});
  function measureClip(node: HTMLElement, key: string) {
    const ro = new ResizeObserver(() => {
      clipOverflow[key] = node.scrollHeight - node.clientHeight > 1;
    });
    ro.observe(node);
    return {
      destroy(): void {
        ro.disconnect();
      },
    };
  }

  /// `measureClip` for a message rendered without the clip: whether its content
  /// is taller than the cap, i.e. whether collapsing it would hide anything.
  /// Gives an expanded-by-default prompt or reply a collapse toggle only when it
  /// is long enough to need one.
  function measureUnclipped(node: HTMLElement, key: string) {
    const ro = new ResizeObserver(() => {
      const remPx = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
      clipOverflow[key] = node.scrollHeight - PREVIEW_CAP_REM * remPx > 1;
    });
    ro.observe(node);
    return {
      destroy(): void {
        ro.disconnect();
      },
    };
  }

  /// A tool call a collapsed preview hides. A delivered code review is answer
  /// content: the preview shows its card, so it isn't hidden.
  function isHiddenTool(item: AgentTurn["items"][number]): boolean {
    return item.item_kind === "tool" && !isDeliveredReview(item);
  }

  /// Whether a collapsed preview hides anything beyond its height: a tool
  /// call, reasoning, or a review's finding details (its rows don't open while
  /// collapsed, so even a short review needs the response's Expand to reach
  /// them). A review is still not a hidden tool *call* for the label.
  function turnHasHiddenDetail(turn: AgentTurn): boolean {
    return turn.items.some(
      (i) =>
        isHiddenTool(i) ||
        (i.item_kind === "text" && i.kind === "thinking") ||
        (i.item_kind === "tool" && isDeliveredReview(i) && i.facet.findings.length > 0),
    );
  }

  function responseHasDataHidden(turn: AgentTurn, isExpandedResponse: boolean): boolean {
    return (
      turnHasHiddenDetail(turn) ||
      (isExpandedResponse && answerTextOf(turn) !== lastAnswerTextOf(turn))
    );
  }

  /// Whether collapsing a response would hide something, so a toggle is
  /// meaningful. An older response's clipped preview hides tool calls /
  /// reasoning; a recent or latest one collapses to its final answer block,
  /// which also drops earlier answer text. Either way the collapsed text is
  /// height-clipped, so a response taller than the cap has more too (the
  /// `clipOverflow` half — measured clipped while compact, unclipped while
  /// expanded).
  function responseHasMore(turn: AgentTurn, key: string, isExpandedResponse: boolean): boolean {
    if (responseHasDataHidden(turn, isExpandedResponse)) return true;
    return clipOverflow[key] ?? false;
  }

  /// Summary line for a collapsed response's hidden detail, or null when nothing
  /// non-text is hidden. Surfaced above the collapsed body so it's clear that
  /// tool calls / reasoning are tucked away — a clip's fade only signals hidden
  /// *text*.
  function hiddenItemsLabel(turn: AgentTurn): string | null {
    const tools = turn.items.filter(isHiddenTool).length;
    const hasReasoning = turn.items.some((i) => i.item_kind === "text" && i.kind === "thinking");
    const parts: string[] = [];
    if (tools > 0) parts.push(`${tools} tool ${tools === 1 ? "call" : "calls"}`);
    if (hasReasoning) parts.push("reasoning");
    if (parts.length > 0) return parts.join(" · ");
    return null;
  }

  /// `hiddenItemsLabel` for a fan-out column — the first agent turn with hidden
  /// detail (a column is one `(send_id, agent_id)` turn in practice).
  function columnHiddenLabel(colRows: NonUserRow[]): string | null {
    for (const r of colRows) {
      if (r.kind === "agent") {
        const label = hiddenItemsLabel(r.turn);
        if (label !== null) return label;
      }
    }
    return null;
  }

  /// Shared footprint for the in-transcript meta-row icon buttons (preview
  /// toggle, fan-out toggle-all). Mirrors `CopyButton` so adjacent compact
  /// controls share the same hover treatment.
  const META_ICON_BUTTON =
    "text-muted hover:text-fg hover:bg-control-hover flex h-[26px] w-[26px] items-center justify-center rounded-full border border-transparent transition-colors";

  /// Send ids that are queued (dispatched, not yet started) across the project's
  /// agents — the per-agent `pending_sends` minus any being cancelled. A
  /// single-recipient queued send has a user message but no agent turn yet
  /// (turn_start removes the pending entry), so we render a "queued…" affordance
  /// under it — the single-send equivalent of a fan-out column's queued state.
  const queuedSendIds = $derived.by(() => {
    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const set = new Set<string>();
    for (const agent of agents) {
      for (const p of runtimes[agent.id]?.pending_sends ?? []) {
        // A queued compaction shares this list but not this affordance — it has
        // no user row to hang under, and renders its own row instead.
        if (!p.cancel_requested && p.kind !== "compaction") set.add(p.send_id);
      }
    }
    return set;
  });

  /// `${agent_id}:${send_id}` keys of turns owned by a non-completed Outcome
  /// marker (cancelled/failed). The marker is the authority for a non-completed
  /// turn's status (the journal owns non-completed outcomes), so a standalone
  /// agent row whose turn is in this set must not render the live "Working…"
  /// footer (its harness status can read `streaming` for a cancelled-mid Claude
  /// turn) nor its own status chip (which would contradict the marker — e.g. a
  /// `failed`-on-disk Codex turn beside a `cancelled` marker). This is the
  /// single-recipient analog of the fan-out column's `colHasOutcome`; the
  /// backend stamps `send_id` on both the turn and its marker, so the join is
  /// exact. Turns with no `send_id` (pre-journaling/imported) are never in the
  /// set and render unchanged.
  const turnsWithOutcome = $derived.by(() => {
    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const set = new Set<string>();
    for (const row of rows) {
      if (row.kind === "outcome") set.add(`${row.agent_id}:${row.send_id}`);
    }
    return set;
  });

  function hasOutcomeFor(turn: AgentTurn): boolean {
    return turn.send_id !== undefined && turnsWithOutcome.has(`${turn.agent_id}:${turn.send_id}`);
  }

  function agentName(agentId: string): string {
    return agentById[agentId]?.name ?? "unknown";
  }

  function agentBorderColor(agentId: string): string {
    const harness = agentById[agentId]?.harness;
    return harness ? HARNESS_COLOR[harness] : "var(--border)";
  }

  /// A fan-out column's copyable prose: the joined answer text of its agent
  /// turns (reasoning + tool calls excluded — see `answerTextOf`).
  function columnText(colRows: NonUserRow[]): string {
    return colRows
      .filter((r) => r.kind === "agent")
      .map((r) => copyTextOf(r.turn, agentCopy.mode))
      .filter((t) => t.length > 0)
      .join("\n\n");
  }

  function fanoutText(columns: Extract<RenderBlock, { kind: "fanout" }>["columns"]): string {
    return columns
      .map((col) => {
        const text = columnText(col.rows);
        if (text.length === 0) return "";
        return `${agentName(col.agent_id)}:\n\n"""\n${text}\n"""`;
      })
      .filter((t) => t.length > 0)
      .join("\n\n");
  }

  /// A fan-out column's timestamp: its latest agent turn's start, or "" (queued).
  function columnAt(colRows: NonUserRow[]): string {
    for (let i = colRows.length - 1; i >= 0; i--) {
      const r = colRows[i]!;
      if (r.kind === "agent") return r.turn.started_at;
    }
    return "";
  }

  /// Show the model only for a completed turn without a journal outcome marker,
  /// because the marker determines whether the turn was cancelled or failed.
  /// An Antigravity turn carries the model's id, which `agy` users know by its
  /// display name; the other harnesses' footers show the id they reported.
  function modelOf(turn: AgentTurn): string | undefined {
    if (turn.status !== "complete" || hasOutcomeFor(turn) || turn.model === undefined) {
      return undefined;
    }
    return agentById[turn.agent_id]?.harness === "antigravity"
      ? modelLabel("antigravity", turn.model)
      : turn.model;
  }

  /// Show effort only for a completed turn without a journal outcome marker.
  /// Otherwise effort could render on its own even when the model is hidden.
  function effortOf(turn: AgentTurn): string | undefined {
    return turn.status === "complete" && !hasOutcomeFor(turn) ? turn.effort : undefined;
  }

  /// A fan-out column's runtime selection footer: latest agent turn wins, matching
  /// `columnAt` and the copy aggregation's "column owns its agent rows" contract.
  function columnModel(colRows: NonUserRow[]): string | undefined {
    for (let i = colRows.length - 1; i >= 0; i--) {
      const r = colRows[i]!;
      if (r.kind === "agent") return modelOf(r.turn);
    }
    return undefined;
  }

  function columnEffort(colRows: NonUserRow[]): string | undefined {
    for (let i = colRows.length - 1; i >= 0; i--) {
      const r = colRows[i]!;
      if (r.kind === "agent") return effortOf(r.turn);
    }
    return undefined;
  }

  function columnMessageIdentity(colRows: NonUserRow[]): MessageIdentity | undefined {
    for (let i = colRows.length - 1; i >= 0; i--) {
      const row = colRows[i]!;
      if (row.kind === "agent") {
        return messageIdentityForRow(row, agentById[row.turn.agent_id]?.harness);
      }
    }
    return undefined;
  }

  /// Per-turn model and effort read as one identity ("what this turn ran on"),
  /// so they render as `model (effort)` rather than two loose columns. Effort
  /// alone renders bare — a lone `(high)` reads as a fragment, and the pairing
  /// is only meaningful when there is a model to qualify. Harness-agnostic:
  /// Claude, Codex, and Antigravity all supply effort when one was selected.
  function modelWithEffort(model: string | undefined, effort: string | undefined): string {
    if (!model) return effort ?? "";
    return effort ? `${model} (${effort})` : model;
  }

  function formatTime(iso: string): string {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return "";
    return d.toLocaleString(undefined, {
      month: "short",
      day: "numeric",
      hour: "numeric",
      minute: "2-digit",
    });
  }

  /// Ticking clock for the live footer's counters — the running turn's elapsed
  /// time and the quiet "No response" silence. Updated once per second while
  /// the component is mounted; `now` is read only inside live-turn footers, so
  /// each tick re-renders one text node per running turn and nothing at all
  /// when no turn is live.
  let now = $state(Date.now());
  $effect(() => {
    const id = setInterval(() => {
      now = Date.now();
    }, 1000);
    return () => clearInterval(id);
  });

  /// Elapsed time of a running turn. An unparseable `started_at` yields NaN,
  /// which formatDuration clamps to "0s".
  function turnElapsedMs(startedAt: string): number {
    return now - Date.parse(startedAt);
  }

  /// What a quiet turn is waiting on, for the live footer: first the
  /// sub-agents it waits on (a task whose starting tool call is still running
  /// in this turn), else the work it handed off to the background. The label
  /// names the most recently active task of that kind; `count` is how many of
  /// that kind are open. `undefined` when no task is open.
  function quietWork(
    turn: AgentTurn,
    tasks: OpenTask[],
  ): { label: string; count: number } | undefined {
    const runningCalls = new Set(
      turn.items.flatMap((item) =>
        item.item_kind === "tool" &&
        item.completed_at === undefined &&
        item.stopped_at === undefined
          ? [item.tool_use_id]
          : [],
      ),
    );
    const waitedOn = tasks.filter(
      (task) => task.tool_use_id !== undefined && runningCalls.has(task.tool_use_id),
    );
    const [kind, group] = waitedOn.length > 0 ? ["Sub-agent", waitedOn] : ["Background", tasks];
    const latest = group.at(-1);
    if (latest === undefined) return undefined;
    return { label: `${kind}: ${latest.activity ?? latest.description}`, count: group.length };
  }

  /// Elapsed silence for a quiet turn: the timer fired one full
  /// HEARTBEAT_TIMEOUT_MS after the last activity, so true silence is the time
  /// since `quiet_since` plus that threshold. Starts at one HEARTBEAT_TIMEOUT_MS
  /// when the indicator first appears and counts up.
  function quietElapsedMs(quietSince: string): number {
    return now - Date.parse(quietSince) + HEARTBEAT_TIMEOUT_MS;
  }

  /// A fan-out column's state, derived from its rows. A non-completed **outcome
  /// marker** (cancelled/failed, journal-sourced) is *authoritative* and outranks
  /// the harness-derived agent status: the journal is the source of truth for
  /// non-completed outcomes (`TurnStatus` has no `cancelled`), so a cancelled turn
  /// that the parser persisted as `streaming`/`failed` — or `complete` in the
  /// cancel-after-end race — still reads `cancelled`/`failed` here, not a live
  /// spinner or a mislabel. This is safe because a fan-out column is a single
  /// `(send_id, agent_id)` pair: the marker can only belong to *this* column's
  /// turn (if columns ever span sends, this must become send-scoped). Otherwise
  /// the agent turn's status, else "queued" (dispatched, no turn yet).
  /// "streaming"/"queued" are *live* — they keep cancel-send active.
  type ColumnState = "queued" | "streaming" | "complete" | "failed" | "cancelled";
  function columnState(colRows: NonUserRow[]): ColumnState {
    for (let i = colRows.length - 1; i >= 0; i--) {
      const r = colRows[i]!;
      if (r.kind === "outcome") return r.status;
    }
    for (let i = colRows.length - 1; i >= 0; i--) {
      const r = colRows[i]!;
      if (r.kind === "agent") return r.turn.status;
    }
    return "queued";
  }

  // Scroll behaviour, the way chat apps work: while the user is at the bottom the
  // view follows new content (streaming tokens, new sends); otherwise it holds
  // its position on *any* height change — a message collapsing/expanding, a
  // fan-out toggling, the live cap being removed when a turn completes — so
  // nothing jerks and whatever the user clicked stays put. We measure height
  // changes with a ResizeObserver and re-anchor ourselves. The app's WKWebView
  // does not implement CSS scroll anchoring (`CSS.supports("overflow-anchor",
  // "none")` is false there), so `reanchor` is the only thing holding the
  // reading place in production. The browser suite's WebKit DOES anchor
  // natively, and would quietly cover for a failed hold — which is how the
  // reveal-stuck bug passed the suite. The suite now turns it off everywhere
  // (`tests/browser-setup.ts`); the container also sets `overflow-anchor: none`
  // itself, so it keeps `reanchor` as the single mechanism even if a future
  // WKWebView ships native anchoring.
  let container = $state<HTMLDivElement | null>(null);
  let content = $state<HTMLDivElement | null>(null);
  // Pin attribution (user-up unpins, user-down near the bottom re-pins,
  // clamps and our own writes are inert) lives in the shared tracker — see
  // $lib/scrollPin.ts for the state machine. The inner live caps run their own
  // instances in `liveScroll`, so outer and inner cannot drift apart.
  const outerPin = createPinTracker();

  /// Add every key the rules now expand to `retainedExpandedKeys`. Always safe,
  /// so it runs straight off a rules change — which can land before the scroll
  /// tracker reflects a scroll the user just made.
  function growRetainedExpanded(): void {
    const computed = untrack(() => computedExpandedKeys);
    const held = untrack(() => retainedExpandedKeys);
    if ([...computed].some((key) => !held.has(key))) {
      retainedExpandedKeys = new Set([...held, ...computed]);
    }
  }

  /// Drop held keys the rules no longer expand — the owed collapses. Only for a
  /// reader at the bottom, and only from paths that have just sampled the scroll
  /// position: `reanchor`'s at-the-bottom branch and the return-to-bottom
  /// transition in `syncPin`. A missed
  /// call only leaves something expanded until the next pass. Assigns only on a
  /// real change — the pinned pass runs on every streamed chunk, and a fresh set
  /// each time would re-derive every block's default.
  function resetRetainedExpanded(): void {
    const computed = untrack(() => computedExpandedKeys);
    const held = untrack(() => retainedExpandedKeys);
    if (computed.size !== held.size || [...computed].some((key) => !held.has(key))) {
      retainedExpandedKeys = computed;
    }
  }

  $effect(() => {
    void computedExpandedKeys;
    growRetainedExpanded();
  });
  // The user's saved gap from the bottom, updated only by real scrolls. Holding
  // it constant across a resize keeps every element whose content-below is
  // unchanged (e.g. the toggle you just clicked) at the same place on screen.
  let distanceFromBottom = 0;

  function geometryOf(el: Element): ScrollGeometry {
    return {
      scrollTop: el.scrollTop,
      scrollHeight: el.scrollHeight,
      clientHeight: el.clientHeight,
    };
  }

  // The block at the top of the viewport (re-captured on every user scroll and
  // after every re-anchor pass), its offset from the viewport top, and its
  // height at capture time — what the user chose to read. While unpinned,
  // restoring this anchor is the only correction that keeps the reading
  // position still regardless of WHERE a height change happened: gap-from-bottom
  // maintenance shifts the view by exactly the change whenever it happens below
  // the viewport (a streaming response growing, a new turn arriving — the
  // read-while-streaming bug), and an upward reveal prepends a batch ABOVE it.
  // The gap is kept for two cases only:
  // - the change happened INSIDE the anchor block (its own height moved) and
  //   the block is settled: the user expanded/collapsed the thing they're
  //   looking at, and the contract there is "the toggle I clicked stays put" —
  //   which gap-hold provides, since the toggle sits below the growth
  //   (footer-anchor test). In-block growth attributed to STREAM APPEND (see
  //   the `streamAppend` provenance test in `reanchor`) is the opposite: it
  //   lands at the block's bottom, below what the user is reading, so the
  //   anchor restore applies despite the height change — otherwise an
  //   unpinned view inside a viewport-spanning streaming message would keep
  //   following the stream at a held gap;
  // - the anchor target is unreachable: content below shrank past the clamp (a
  //   real collapse), where the contract is "hold the gap, don't slam into the
  //   bottom" (scroll-hold tests).
  let anchorEl: Element | null = null;
  let anchorOffset = 0;
  let anchorHeight = 0;
  // Whether the anchor block hosted a live streaming region at capture time.
  // Lets `reanchor` recognize the live→settled completion transition, where
  // the region unmounts before the pass runs. ASSIGNED on every capture, never
  // OR-accumulated — a stale `true` would waive the anchor-height check for
  // every future toggle in a block that once streamed.
  let anchorHadLiveRegion = false;

  function captureAnchor(): void {
    anchorEl = null;
    anchorHadLiveRegion = false;
    if (!container || content === null) return;
    const viewportTop = container.getBoundingClientRect().top;
    // Blocks are in document order, so the first one whose bottom edge crosses
    // the viewport top is binary-searchable.
    const kids = content.children;
    let lo = 0;
    let hi = kids.length - 1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (kids[mid]!.getBoundingClientRect().bottom > viewportTop) {
        anchorEl = kids[mid]!;
        hi = mid - 1;
      } else {
        lo = mid + 1;
      }
    }
    if (anchorEl === null) {
      anchorOffset = 0;
      anchorHeight = 0;
      return;
    }
    const rect = anchorEl.getBoundingClientRect();
    anchorOffset = rect.top - viewportTop;
    anchorHeight = rect.height;
    anchorHadLiveRegion = anchorEl.querySelector("[data-live-region]") !== null;
  }

  /// Classify whatever movement has happened since the tracker last saw this
  /// scroller and fold it into the pin/anchor bookkeeping. Driven by the
  /// container's `scroll` events, and by `reanchor` while the tracker holds
  /// unattributed input evidence (`gesturePending` — without it there is
  /// nothing of the user's to lose, and sampling anyway would misread
  /// engine-only movement, such as the `scrollTop` clamp to 0 that a mid-flush
  /// remount produces, as a scroll to the top):
  /// `scroll` is delivered asynchronously (at the next rendering update),
  /// while a streamed chunk re-anchors within the same frame it arrives, so a
  /// correction routinely lands BEFORE the event for the user's own scroll.
  /// Its `notifyProgrammaticWrite` would then adopt the corrected position as
  /// the baseline and the pending event would compute a zero delta — the
  /// user's movement erased, which is why scrolling back down to re-pin failed
  /// while a turn was streaming. Sampling here first makes the correction see
  /// the movement instead of overwriting it.
  function syncPin(source: SampleSource): void {
    if (!container) return;
    const sampled = geometryOf(container);
    const pinnedBefore = outerPin.pinned;
    const attribution = outerPin.onScrollEvent(sampled, source);
    debugSample("outer", attribution, sampled, pinnedBefore, outerPin.pinned);
    if (!pinnedBefore && outerPin.pinned) resetRetainedExpanded();
    // Genuine user movement relocates the reading position; clamps, elastic
    // overscroll and noise must not overwrite a still-valid anchor OR the
    // stored gap. A collapse's clamp event can fire BEFORE the ResizeObserver
    // pass that corrects it — stomping the gap with the clamped value (zero)
    // there would make the pass's gap-hold reproduce the slammed-to-bottom
    // position instead of restoring the user's place (the scroll-hold
    // contract). A real scroll also cancels any pending clicked-control hold:
    // the user moved on.
    if (attribution === "up" || attribution === "down") {
      clearClickIntent();
      if (revealAwaitingReanchor) {
        // Not a recapture (see `revealAwaitingReanchor`), but the movement is
        // the reader's and must survive the restore.
        revealHeldDelta += outerPin.lastSampleDelta;
        return;
      }
      distanceFromBottom = container.scrollHeight - container.scrollTop - container.clientHeight;
      captureAnchor();
    }
  }

  /// How a wheel should reach a scroller's tracker. Single-sourced because the
  /// transcript and the caps must answer it identically; the same rule in two
  /// places is the drift this module exists to prevent.
  ///
  /// - `"ignore"` — not scroll input for this element at all.
  /// - `"intent"` — the direction is the user's, but THIS scroller will not
  ///   move: a wheel a nested cap consumed, or a downward wheel on a view
  ///   already at the bottom. It must still end an upward run (otherwise a
  ///   decisive downward gesture never cancels the sub-threshold nudges before
  ///   it, and the user unpins from input that was net downward), but it must
  ///   NOT arm movement evidence for a movement that will never arrive.
  /// - `"gesture"` — direction AND expected movement.
  ///
  /// Upward input that cannot move the scroller is `"ignore"`, not `"intent"`:
  /// an upward swipe over a transcript too short to scroll is not an escape
  /// from anything, and treating it as one switched auto-follow off before a
  /// reply had even arrived.
  function wheelRouting(el: HTMLElement, event: WheelEvent): "ignore" | "intent" | "gesture" {
    if (event.deltaY === 0) return "ignore"; // a horizontal swipe
    if (event.ctrlKey) return "ignore"; // pinch-zoom arrives as a ctrl-wheel
    if (event.defaultPrevented) return "ignore"; // a descendant already took it
    if (el.scrollHeight - el.clientHeight <= 1) return "ignore"; // nothing to scroll
    if (event.deltaY < 0) return el.scrollTop > 1 ? "gesture" : "ignore";
    return el.scrollTop + el.clientHeight < el.scrollHeight - 1 ? "gesture" : "intent";
  }

  /// Whether this wheel was aimed at a nested live cap THAT WILL CONSUME IT.
  /// Such a wheel reaches the transcript by bubbling, and the transcript will
  /// not move for it, so it carries intent but never provenance (see the
  /// tracker header). Consumption is decided by the same routing rule the cap
  /// itself uses: a region that cannot scroll in the wheel's direction — a
  /// standalone stream's overflow-visible region, a cap already at the edge
  /// the wheel pushes toward — passes the movement through to the transcript,
  /// which then deserves full provenance. Membership alone was the shipped
  /// bug: every wheel over a standalone stream's text was downgraded to
  /// intent, so a small scroll up released the pin but never re-captured the
  /// reading position, and each chunk restored the view to the bottom.
  /// (WebKit can latch a gesture to the cap after it hits an edge and swallow
  /// the chained movement; the evidence that arms for it then expires after
  /// GESTURE_GRACE quiet samples rather than misattributing anything.)
  function fromCap(event: WheelEvent): boolean {
    const target = event.target instanceof Element ? event.target : null;
    const region = target?.closest("[data-live-region]");
    if (!(region instanceof HTMLElement)) return false;
    return wheelRouting(region, event) === "gesture";
  }

  /// Real input the transcript received: the ground truth for whether the
  /// user wants to follow. Registered passively — this is the app's hottest
  /// scroll surface and nothing here cancels a default action.
  ///
  /// Wheel and trackpad ONLY, deliberately. Keyboard scrolling of the
  /// transcript is not a supported interaction: the scroll container is not a
  /// tab stop, so the keys reach it only from a control focused inside a
  /// message. Scrollbar interaction emits no wheel events at all, and an
  /// evidence-free escape is deliberately unsupported — see the tracker
  /// header for why every geometry-based attempt at one failed.
  $effect(() => {
    const el = container;
    if (el === null) return;
    const onWheel = (event: WheelEvent): void => {
      const routing = wheelRouting(el, event);
      if (routing === "ignore") return;
      // A wheel aimed at a nested cap reaches the transcript too, and its
      // direction is still the user's, so it feeds the unpin accumulator. But
      // the transcript may not move for it, so it arms no evidence. Note what
      // this does and does not buy: a reader sitting AT the bottom sees no
      // change, because the hold target is a zero gap and holding is the same
      // picture as following. Where it shows is a reader holding a place in
      // history — column scrolling never drags them.
      const flipped =
        routing === "intent" || fromCap(event)
          ? outerPin.notifyIntent(event.deltaY)
          : outerPin.notifyGesture(event.deltaY);
      debugInput("outer", event.deltaY > 0 ? "wheel-down" : "wheel-up", event.deltaY);
      if (flipped && container) {
        // Capture what the reader is looking at NOW. The pin flipped in this
        // handler, so no sample did it for us — and a cap-origin unpin never
        // produces one at all, since the transcript itself does not move.
        // Without this the hold reproduces the last captured gap, which for a
        // reader at the bottom is zero: auto-follow "off" that still follows.
        distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
        captureAnchor();
        debugTransition("outer", "UNPIN (input)", geometryOf(container));
      }
    };
    el.addEventListener("wheel", onWheel, { passive: true });
    const detachProbe = attachPointerProbe(el);
    return () => {
      el.removeEventListener("wheel", onWheel);
      detachProbe?.();
    };
  });

  // Whether the previous reanchor pass saw conversation rows. Drives the
  // empty→first-rows transition below; not reactive state (only reanchor
  // reads/writes it).
  let hadRows = false;

  // Provenance for in-anchor height changes (see the anchor comment above):
  // `lastReanchorRevision` tells a pass whether transcript CONTENT changed
  // since the previous pass — stream chunks bump the revision; user
  // expand/collapse toggles never do (preview state lives outside the store).
  let lastReanchorRevision = -1;

  // Clicked-control hold. When the user clicks a control that reshapes
  // settled content (every such control carries `data-layout-toggle`), the
  // contract is "the control I clicked stays put" — stronger than any gap or
  // block-top correction, and it must win even when a streamed chunk lands in
  // the same pass. The capture-phase listener records the control and its
  // viewport position BEFORE the control's own handler mutates anything; the
  // next re-anchor passes (at most two — the content-signal pass and the
  // ResizeObserver pass) restore the control to that position instead of
  // running the anchor/gap machinery. ONLY marked controls arm this: a copy
  // button or link must not divert the correction of an unrelated streaming
  // block, and a control whose click resizes nothing produces a zero-drift
  // no-op for its held passes. A genuine user scroll cancels the hold (the
  // user moved on), and pass-count expiry — not wall-clock — keeps it
  // deterministic under test.
  let intentEl: Element | null = null;
  let intentTop = 0;
  let intentPasses = 0;

  function clearClickIntent(): void {
    intentEl = null;
    intentPasses = 0;
  }

  $effect(() => {
    const el = container;
    if (el === null) return;
    const arm = (event: MouseEvent): void => {
      const target = event.target instanceof Element ? event.target : null;
      const control = target?.closest("[data-layout-toggle]") ?? null;
      if (control === null) return;
      intentEl = control;
      intentTop = control.getBoundingClientRect().top;
      intentPasses = 2;
    };
    el.addEventListener("click", arm, { capture: true });
    return () => el.removeEventListener("click", arm, { capture: true });
  });

  /// Pin to the bottom when the user is already there; otherwise keep what the
  /// user is reading still: anchor-restore when the change landed elsewhere,
  /// gap-hold when it landed inside the anchor block or past the clamp (see
  /// the anchor comment above). `notifyProgrammaticWrite` after every write
  /// here is load-bearing, not hygiene: it makes the `scroll` event our own
  /// write triggers compute a zero delta and change nothing. Without it, a
  /// gap-hold write (a downward `scrollTop` move) would read as the user
  /// scrolling down and re-pin anyone who had just unpinned within the
  /// threshold of the bottom.
  function reanchor(): void {
    if (!container) return;
    // Sample before correcting: it folds in user movement whose `scroll`
    // event hasn't been delivered yet (see `syncPin`), so the correction
    // works from where the user actually is. Unconditional because it costs
    // nothing — un-gestured movement classifies as "none" and cannot stomp
    // the anchor, and a `"pass"` sample does not age input evidence.
    syncPin("pass");
    if (revealAwaitingReanchor) {
      // Restore to the pre-reveal reading place, moved by whatever the reader
      // scrolled while the batch mounted. Both the anchor and the gap carry it,
      // so the fallback gap-hold below keeps the movement too. Scrolling up is
      // a negative delta: the anchor sits lower on screen, the gap grows.
      anchorOffset -= revealHeldDelta;
      distanceFromBottom -= revealHeldDelta;
      endRevealHold();
    }
    // Consume this pass's provenance inputs up front so every exit path
    // advances them. `untrack` keeps the callers' dependency sets unchanged
    // (the scrollSignal effect already depends on the revision via the signal).
    const revision = untrack(() => getTranscriptRevision());
    const revisionChanged = revision !== lastReanchorRevision;
    lastReanchorRevision = revision;
    // The empty state — the one-line placeholder or the onboarding block — is
    // a document, not a conversation: it reads top-down and has no "newest
    // content" to follow, so auto-scroll never touches it. Without this, a
    // taller-than-viewport onboarding block mounts scrolled to its tail.
    // `untrack` keeps the scrollSignal effect's dependency set unchanged.
    if (untrack(() => rows.length) === 0) {
      hadRows = false;
      return;
    }
    // First rows after the empty state: re-pin unconditionally, wherever the
    // user had scrolled within the block — the conversation starts at the
    // newest message and follows streaming, per the chat contract.
    if (!hadRows) {
      hadRows = true;
      outerPin.setPinned(true, geometryOf(container));
    }
    if (outerPin.pinned) {
      // Auto-follow owns the view; any pending clicked-control hold is moot.
      clearClickIntent();
      resetRetainedExpanded();
      container.scrollTop = container.scrollHeight;
      outerPin.notifyProgrammaticWrite(geometryOf(container));
      debugWrite("outer", geometryOf(container));
      return;
    }
    const maxScroll = container.scrollHeight - container.clientHeight;
    // Clicked-control hold (see `intentEl` above): restore the clicked
    // control's viewport position and skip the anchor/gap machinery for this
    // pass. Falls through when the target is out of range (the resize pushed
    // it past the scroll limits — the ordinary contracts take over).
    if (intentPasses > 0) {
      intentPasses -= 1;
      if (intentEl?.isConnected === true) {
        const drift = intentEl.getBoundingClientRect().top - intentTop;
        const target = container.scrollTop + drift;
        if (target >= 0 && target <= maxScroll) {
          if (drift !== 0) container.scrollTop = target;
          distanceFromBottom =
            container.scrollHeight - container.scrollTop - container.clientHeight;
          outerPin.notifyProgrammaticWrite(geometryOf(container));
          debugWrite("outer", geometryOf(container));
          captureAnchor();
          return;
        }
      } else {
        clearClickIntent();
      }
    }
    debugNote("outer", "reanchor pass: UNPINNED path", distanceFromBottom);
    let anchored = false;
    if (anchorEl?.isConnected === true) {
      const rect = anchorEl.getBoundingClientRect();
      const drift = rect.top - container.getBoundingClientRect().top - anchorOffset;
      const target = container.scrollTop + drift;
      // Waive the height-equality check only for stream append: the anchor
      // block hosts (or hosted, for the completion transition) a live region,
      // and transcript content actually changed since the last pass.
      // Membership alone is NOT provenance — a fan-out block holds settled
      // columns alongside a streaming sibling, and a toggle there must keep
      // the strict gap-hold contract. A toggle CLICK that collides with a
      // same-pass chunk never reaches here at all: the clicked-control hold
      // above wins outright.
      const streamAppend =
        revisionChanged &&
        (anchorHadLiveRegion || anchorEl.querySelector("[data-live-region]") !== null);
      if ((rect.height === anchorHeight || streamAppend) && target >= 0 && target <= maxScroll) {
        if (drift !== 0) container.scrollTop = target;
        // The gap genuinely changed (the height change landed elsewhere);
        // keep the stored gap honest so a later gap-hold corrects from
        // reality, not a stale value.
        distanceFromBottom = container.scrollHeight - container.scrollTop - container.clientHeight;
        anchored = true;
      }
    }
    if (!anchored) {
      container.scrollTop = maxScroll - distanceFromBottom;
    }
    outerPin.notifyProgrammaticWrite(geometryOf(container));
    debugWrite("outer", geometryOf(container));
    // The just-settled position is the new reference: an expand that fell back
    // to gap-hold must not keep suppressing anchor-restore for the unrelated
    // changes that follow it (e.g. streaming resuming below).
    captureAnchor();
  }

  /// A local send force-pins this transcript only when one of its visible agents
  /// is a recipient. Submitting is the user's explicit request to see that
  /// response, wherever they had scrolled, but unrelated panes must keep their
  /// reading place. Runs before the first chunk arrives, so auto-follow is
  /// engaged when streaming starts. Seeded with the current project sequence so
  /// a mount does not replay an earlier send.
  // Keyed by project and seeded on first sighting rather than at mount: the
  // instance is remounted per project today, but reading `projectId` outside
  // the effect would silently capture the mount-time value if that ever
  // changed.
  // A plain object, not a Map: this is bookkeeping the effect reads and writes
  // itself, never rendered, so reactivity would be overhead — and the lint
  // rule steering Map usage toward SvelteMap exists for the reactive case.
  const seenSendSeq: Record<ProjectId, number> = {};
  $effect(() => {
    // `?? 0` so "no send yet" is a value: without it the first real send is
    // indistinguishable from the first sighting and gets adopted as history.
    const localSend = getLocalSend(projectId);
    const seq = localSend?.seq ?? 0;
    const seen = seenSendSeq[projectId];
    seenSendSeq[projectId] = seq;
    // A send that predates this transcript's first sighting is history, not a
    // request: adopt the sequence without following.
    if (seen === undefined || seq === seen) return;
    const targetsThisTranscript = agents.some(
      (agent) => (localSend?.recipientSeqs[agent.id] ?? 0) > seen,
    );
    if (!targetsThisTranscript) return;
    if (!container) return;
    debugNote("outer", "local send force-pin", seq);
    outerPin.setPinned(true, geometryOf(container));
    distanceFromBottom = 0;
    // Explicit, though the send's own transcript write also schedules a pass:
    // this makes the force-pin's outcome independent of which effect runs
    // first. Not duplicate work — remove it and the ordering decides.
    reanchor();
  });

  /// Content-change signal for the re-anchor effect. The store's transcript
  /// revision covers every produced-content write (it bumps in `setTranscript`
  /// — see its single-writer contract); `rows.length` covers overlay-driven
  /// structure (queued rows, journal outcome markers) that doesn't pass
  /// through the store writer. This replaces a full digest walk over every
  /// row's text/output lengths — O(transcript) of reactive-proxy reads per
  /// streamed chunk. String-joined so a simultaneous +1/−1 in the two parts
  /// can't alias to an unchanged sum. This reactive path also keeps
  /// follow-the-bottom testable under jsdom, where the ResizeObserver layout
  /// path is inert.
  const scrollSignal = $derived(`${getTranscriptRevision()}:${rows.length}`);

  $effect(() => {
    void scrollSignal;
    reanchor();
  });

  /// Height changes with no data change — a message collapsing/expanding, a
  /// fan-out toggling, the live cap dropping when a turn completes, or the
  /// composer resizing the transcript viewport — re-anchor too. WebKit (the
  /// Tauri webview) has no native CSS scroll-anchoring, so the observer drives
  /// it for us.
  $effect(() => {
    const viewport = container;
    const body = content;
    if (viewport === null || body === null) return;
    const ro = new ResizeObserver(reanchor);
    ro.observe(body);
    ro.observe(viewport);
    return () => ro.disconnect();
  });

  /// Upward reveal: a sentinel above the block list (rendered only while history
  /// is windowed off the top) is watched by an IntersectionObserver rooted on the
  /// scroll container; reaching it mounts the next older batch (`revealOlder`).
  /// The sentinel lives OUTSIDE `content`, so `captureAnchor` (which scans
  /// `content.children`) never anchors on it.
  ///
  /// A cursor decrement changes neither `rows.length` nor the transcript
  /// revision, so the `scrollSignal` re-anchor effect does NOT fire on a reveal —
  /// the ResizeObserver on `content` is the sole, correct trigger, and its
  /// `reanchor` restores the reading position as the prepend grows `content`.
  ///
  /// `revealing` latches one batch per scroll-to-top: it gates re-entry until the
  /// flush settles, and also drives the brief spinner — the reveal is synchronous
  /// (blocks are in memory) but mounting + parsing a batch's Markdown is real work.
  let revealSentinel = $state<HTMLElement | null>(null);
  let revealing = $state(false);
  let pendingReveal = false;
  /// Set from the cursor decrement until the reanchor pass that restores the
  /// reading position. In that window a user-attributed scroll sample must NOT
  /// recapture the anchor or the gap: the batch has already mounted above the
  /// reader, so a capture there lands on a just-revealed block at the jumped
  /// position, and the restore then holds the jump instead of the reader's
  /// place — with the sentinel still in view, so no further reveal ever fires
  /// (the observer needs a transition). Trackpad momentum lands scroll events in
  /// this window routinely: the reveal fires 200px before the top while the
  /// flick is still running.
  ///
  /// The movement itself is kept, not dropped: `revealHeldDelta` accumulates the
  /// user-attributed samples in the window and `reanchor` applies them on top of
  /// the pre-reveal place, so the flick carries through the batch landing.
  let revealAwaitingReanchor = false;
  let revealHeldDelta = 0;

  function endRevealHold(): void {
    revealAwaitingReanchor = false;
    revealHeldDelta = 0;
  }

  function revealOlder(): void {
    debugEvent(
      "outer",
      "reveal",
      () =>
        `pane=${paneId ?? "-"} first=${firstVisibleIndex} blocks=${blocks.length} revealing=${revealing} loadStatus=${loadStatus}`,
    );
    if (firstVisibleIndex === 0) return;
    // A trigger that arrives mid-reveal is REMEMBERED, not dropped: the observer
    // only re-fires on an intersection *change*, so if the sentinel is still in
    // view when the latch releases it would otherwise never reveal again (a stuck
    // window). Coalesced to at most one pending batch.
    if (revealing) {
      pendingReveal = true;
      return;
    }
    revealing = true;
    const heightBefore = content?.offsetHeight ?? 0;
    revealAwaitingReanchor = true;
    revealHeldDelta = 0;
    // Decrement the absolute cursor (and pin the current identity, so the derived
    // uses the cursor rather than the tail fallback). `firstVisibleIndex` reflects
    // it on the next read.
    cursor = Math.max(0, firstVisibleIndex - REVEAL_BATCH);
    frozenIdentity = windowIdentity;
    // The reveal is synchronous (blocks are in memory). Growing `content` fires
    // the ResizeObserver → `reanchor`, which restores the reading position
    // (anchor-restore: the read block's own height is unchanged, only blocks
    // above it mounted). `revealing` gates re-entry to one batch per
    // scroll-to-top and drives the brief spinner; released after the frame.
    requestAnimationFrame(() => {
      revealing = false;
      // No growth means no ResizeObserver pass will end the hold, and nothing
      // above the reader moved — so where they are now IS their place. Recapture
      // it: any movement in the window went uncaptured, and a stale anchor would
      // pull the view back on the next unrelated resize.
      if (revealAwaitingReanchor && (content?.offsetHeight ?? 0) === heightBefore) {
        endRevealHold();
        if (container) {
          distanceFromBottom =
            container.scrollHeight - container.scrollTop - container.clientHeight;
          captureAnchor();
        }
      }
      if (pendingReveal) {
        pendingReveal = false;
        revealOlder();
      }
    });
  }

  $effect(() => {
    const node = revealSentinel;
    const root = container;
    if (node === null || root === null) return;
    // A top `rootMargin` pre-triggers slightly before the sentinel is fully in
    // view, so the older batch is ready as the user reaches the top.
    const io = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          debugEvent(
            "outer",
            "sentinel",
            () =>
              `pane=${paneId ?? "-"} intersecting=${entry.isIntersecting} top=${(entry.boundingClientRect.top - root.getBoundingClientRect().top).toFixed(0)} scrollTop=${root.scrollTop.toFixed(0)}`,
          );
        }
        if (entries.some((entry) => entry.isIntersecting)) revealOlder();
      },
      { root, rootMargin: "200px 0px 0px 0px" },
    );
    io.observe(node);
    return () => io.disconnect();
  });

  /// Navigator jump: bring one block to the top of this pane's view
  /// (`transcriptJump.svelte.ts` requests, addressed by pane). Execution lives
  /// here because all four phases touch this component's private state:
  /// (1) re-pin the window cursor so the target mounts — a *tail* window, so
  /// everything from the target down mounts, paying its markdown parse. The
  /// cursor only ever lowers (monotonic, floored at 0), so a jump costs
  /// nothing once its target is already in the window, but each jump to
  /// something OLDER than the current top grows the window again — the cost is
  /// per-deeper-jump, not once per conversation. Accepted: the user explicitly
  /// asked to go there;
  /// (2) after the flush, measure the compact unit and expand it only when the
  /// compact rendering hides content;
  /// (3) after any expansion flush, align the target block's top with the
  /// container top;
  /// (4) adopt that position as the new anchor reference exactly the way
  /// `reanchor` ends a pass — unpinned, gap captured — so the anchoring
  /// machinery defends the jumped-to position instead of snapping back.
  /// A consumed request can't linger: without consumption, a later remount of
  /// this pane (minimize/restore) would re-execute a stale jump.
  /// Whether `block` renders the row `key` — the request addresses rows, not
  /// blocks, because grouping is pane-dependent (a fan-out is one `f:` block in
  /// a pane showing several recipients but plain rows in a single-recipient
  /// pane; row keys are stable across both shapes).
  function blockContainsRow(block: RenderBlock, key: string): boolean {
    if (block.kind === "row") return block.row.key === key;
    return (
      block.user.key === key || block.columns.some((col) => col.rows.some((r) => r.key === key))
    );
  }

  /// Resolve a navigator row to the exact compact unit that owns it. Fan-out
  /// responses share one scroll block, but each agent column keeps its own
  /// expansion state, so selecting Bob's result must not open Alice's too.
  function expansionTargetForRow(
    block: RenderBlock,
    key: string,
  ): { key: string; defaultCompact: boolean; dataHidden: boolean } | null {
    if (block.kind === "row") {
      if (block.row.key !== key) return null;
      if (block.row.kind === "user") {
        return {
          key: userPreviewKey(block.row.key),
          defaultCompact: defaultCompactFor(userPreviewKey(block.row.key)),
          dataHidden: false,
        };
      }
      if (block.row.kind === "agent" && isCollapsibleResponse(block.row.turn)) {
        const previewKey = agentPreviewKey(block.row.turn.turn_id);
        const expandedResponse = expandedByDefaultKeys.has(previewKey);
        return {
          key: previewKey,
          defaultCompact: defaultCompactFor(previewKey),
          dataHidden: responseHasDataHidden(block.row.turn, expandedResponse),
        };
      }
      return null;
    }
    if (block.user.key === key) {
      return {
        key: userPreviewKey(block.user.key),
        defaultCompact: defaultCompactFor(userPreviewKey(block.user.key)),
        dataHidden: false,
      };
    }
    for (const col of block.columns) {
      if (!col.rows.some((row) => row.kind === "agent" && row.key === key)) continue;
      if (!isCollapsibleColumn(col.rows)) return null;
      const previewKey = fanoutPreviewKey(block.send_id, col.agent_id);
      const expandedResponse = expandedByDefaultKeys.has(previewKey);
      return {
        key: previewKey,
        defaultCompact: defaultCompactFor(previewKey),
        dataHidden: col.rows.some(
          (row) => row.kind === "agent" && responseHasDataHidden(row.turn, expandedResponse),
        ),
      };
    }
    return null;
  }

  let lastHandledJumpSeq = 0;
  $effect(() => {
    const seq = jumpRequest.seq;
    const key = jumpRequest.rowKey;
    if (seq === lastHandledJumpSeq || key === null) return;
    if (paneId === undefined || jumpRequest.paneId !== paneId) return;
    if (jumpRequest.projectId !== projectId) return;
    lastHandledJumpSeq = seq;
    consumeJump(seq);
    const index = untrack(() => blocks.findIndex((block) => blockContainsRow(block, key)));
    if (index === -1) return; // stale key — the row was pruned since indexing
    const targetBlock = untrack(() => blocks[index]!);
    const targetKey = blockKey(targetBlock);
    const expansionTarget = untrack(() => expansionTargetForRow(targetBlock, key));
    if (index < untrack(() => firstVisibleIndex)) {
      debugEvent("outer", "jump", () => `pane=${paneId ?? "-"} cursor -> ${index}`);
      cursor = index;
      frozenIdentity = untrack(() => windowIdentity);
    }
    void tick().then(async () => {
      if (!container || lastHandledJumpSeq !== seq || jumpRequest.seq !== seq) return;
      if (
        expansionTarget !== null &&
        untrack(() => isCompact(projectId, expansionTarget.key, expansionTarget.defaultCompact))
      ) {
        const unit = container.querySelector(
          `[data-preview-key="${CSS.escape(expansionTarget.key)}"]`,
        );
        const clip = unit?.querySelector('[data-testid="preview-clip"]');
        const proseOverflows =
          clip instanceof HTMLElement && clip.scrollHeight - clip.clientHeight > 1;
        if (expansionTarget.dataHidden || proseOverflows) {
          setManyOverrides(projectId, [expansionTarget.key], false);
          await tick();
          if (!container || lastHandledJumpSeq !== seq || jumpRequest.seq !== seq) return;
        }
      }
      const el = container.querySelector(`[data-block-key="${CSS.escape(targetKey)}"]`);
      if (!(el instanceof HTMLElement)) return;
      const delta = el.getBoundingClientRect().top - container.getBoundingClientRect().top;
      container.scrollTop += delta;
      outerPin.setPinned(false, geometryOf(container));
      clearClickIntent();
      distanceFromBottom = container.scrollHeight - container.scrollTop - container.clientHeight;
      captureAnchor();
    });
  });

  /// Top-edge fade for a capped live region, keyed by preview key: true once the
  /// region has scrolled down far enough that content sits above the visible top
  /// (so a mask cues "more above"). Stays off at the very top so the first line
  /// is never faded.
  let liveTopFade = $state<Record<string, boolean>>({});
  const LIVE_TOP_FADE =
    "[mask-image:linear-gradient(to_bottom,transparent_0,black_2.5rem)] [-webkit-mask-image:linear-gradient(to_bottom,transparent_0,black_2.5rem)]";

  /// Bottom-pin for one capped live region, with its own `PinTracker` so each
  /// fan-out column follows or holds independently under the outer transcript's
  /// rules ($lib/scrollPin.ts). The follow-write runs in a `$effect` because
  /// Svelte runs effects only after a chunk is in the DOM; a write before that
  /// leaves the cap one chunk short of the bottom.
  function liveScroll(key: string, signal: () => number): Attachment<HTMLElement> {
    return (node) => {
      const pin = createPinTracker();
      // Columns pin independently, so diagnostics name the column rather than
      // aggregating every cap under one label.
      const scope: PinScope = `cap:${key}`;
      const samplePin = (source: SampleSource): void => {
        const sampled = geometryOf(node);
        const pinnedBefore = pin.pinned;
        const attribution = pin.onScrollEvent(sampled, source);
        debugSample(scope, attribution, sampled, pinnedBefore, pin.pinned);
      };
      const sync = (): void => {
        samplePin("scroll");
        liveTopFade[key] = node.scrollTop > 8;
      };
      const wheel = (event: WheelEvent): void => {
        const routing = wheelRouting(node, event);
        if (routing === "ignore") return;
        const flipped =
          routing === "intent" ? pin.notifyIntent(event.deltaY) : pin.notifyGesture(event.deltaY);
        debugInput(scope, event.deltaY > 0 ? "wheel-down" : "wheel-up", event.deltaY);
        if (flipped) debugTransition(scope, "UNPIN (input)", geometryOf(node));
      };
      node.addEventListener("scroll", sync);
      node.addEventListener("wheel", wheel, { passive: true });
      node.scrollTop = node.scrollHeight;
      pin.notifyProgrammaticWrite(geometryOf(node));
      debugWrite(scope, geometryOf(node));
      liveTopFade[key] = node.scrollTop > 8;
      $effect(() => {
        signal();
        untrack(() => {
          // Sample on every chunk, pinned or not, so the tracker's previous
          // bottom (`lastMax`) keeps up with the stream. With a stale `lastMax`,
          // a wheel to the bottom fails to re-pin the cap if a chunk lands before
          // its `scroll` event and moves the bottom 32px or more, and a downward
          // scroll landing at the stale bottom or less than 32px above it
          // re-pins the cap and jumps it to the end of the stream.
          samplePin("pass");
          if (pin.pinned) {
            node.scrollTop = node.scrollHeight;
            pin.notifyProgrammaticWrite(geometryOf(node));
            debugWrite(scope, geometryOf(node));
          }
          liveTopFade[key] = node.scrollTop > 8;
        });
      });
      return () => {
        node.removeEventListener("scroll", sync);
        node.removeEventListener("wheel", wheel);
        // A completed turn never re-streams, so its top-fade flag is dead now.
        delete liveTopFade[key];
      };
    };
  }

  /// A streaming unit's content-length signal, so `liveScroll`'s follow re-runs
  /// on every streamed token/tool mutation (item counts can stay constant).
  function liveSignalOf(turn: AgentTurn): number {
    let n = turn.items.length;
    for (const item of turn.items) {
      if (item.item_kind === "text") n += item.text.length;
      else n += (item.output?.length ?? 0) + (item.completed_at !== undefined ? 1 : 0);
    }
    return n;
  }
</script>

<!-- `retryBlock` is why Retry can't run right now; the button then stays on
     screen, `aria-disabled` rather than `disabled` so hovering still opens the
     tooltip that says why. -->
{#snippet failureBanner(
  testid: string,
  message: string,
  onRetry: (() => void) | undefined,
  onDetails: () => void,
  retryBlock: string | null = null,
)}
  <div
    class="border-status-failed/40 bg-status-failed-soft/40 mb-3 flex items-center justify-between gap-3 rounded-md border px-3 py-2"
    data-testid={testid}
  >
    <span class="text-status-failed text-xs">{message}</span>
    <div class="flex shrink-0 items-center gap-2">
      {#if onRetry && retryBlock !== null}
        <Tooltip label={retryBlock}>
          {#snippet trigger(props)}
            <Button
              {...props}
              variant="secondary"
              size="sm"
              aria-disabled="true"
              class="cursor-not-allowed opacity-50"
              data-testid={`${testid}-retry`}
            >
              Retry
            </Button>
          {/snippet}
        </Tooltip>
      {:else if onRetry}
        <Button variant="secondary" size="sm" data-testid={`${testid}-retry`} onclick={onRetry}>
          Retry
        </Button>
      {/if}
      <Button variant="ghost" size="sm" data-testid={`${testid}-details`} onclick={onDetails}>
        Details
      </Button>
    </div>
  </div>
{/snippet}

<!-- `live` gates the streaming "Working…" footer (spinner + live cancel button).
     It defaults true for standalone rows; a fan-out column passes false when an
     authoritative non-completed Outcome marker has overridden the column to
     cancelled/failed, so a turn the parser persisted as `streaming` (a turn
     cancelled mid-flight) doesn't reopen with a phantom live affordance on a
     dead turn. -->
<!-- `settled` is NOT derivable from `turn.status` alone: a turn persisted as
     `streaming` (killed mid-flight) that an authoritative outcome marker has
     closed is terminal — callers encode that via `live`, so they pass the
     effective value rather than the widget re-deriving a naive one. -->
{#snippet turnItems(turn: AgentTurn, settled: boolean)}
  <AgentMessageBody {turn} {settled} />
{/snippet}

<!-- `mode` selects how a response renders:
     - `"full"` — everything (text, reasoning, tool calls); the streaming `live`
       cap or the static completed view.
     - `"answer"` — answer prose only, for the height-clipped preview of an older
       response (tool calls + reasoning suppressed).
     - `"final"` — only the final answer prose block (height-clipped at the call
       site), for a recent or latest response the user manually collapsed. The copy button remains independent and can
       still copy only the final answer block.
     The hidden-items indicator above the body (call site) signals what `"answer"`
     / `"final"` tuck away, so a tool-only response needs no in-body placeholder.
     `live` gates the streaming "Working…" footer (a fan-out column passes false
     when an outcome marker has closed a streaming-on-disk turn). -->
{#snippet turnBody(
  turn: AgentTurn,
  live: boolean = true,
  mode: "full" | "answer" | "final" = "full",
  liveCap: boolean = true,
)}
  {#if mode === "final" || mode === "answer"}
    <!-- Collapsed previews sit inside a fixed-height clip, so review cards
         render without expandable rows; expanding the response shows the full
         card. -->
    {#each mode === "final" ? lastAnswerItemsOf(turn) : answerItemsOf(turn) as item, i (i)}
      {#if item.item_kind === "text"}
        <Markdown text={item.text} />
      {:else}
        <FindingsCard facet={item.facet} expandable={false} />
      {/if}
    {/each}
  {:else if turn.status === "streaming" && live}
    <!-- Live cap: streamed content scrolls inside a bounded region (so several
         active agents can't each take over the transcript), bottom-pinned to the
         newest activity. A top mask fades content scrolled above the view; the
         working/cancel footer renders OUTSIDE the scroll region so it stays
         visible regardless of the inner scroll position. -->
    <!-- Cap at 3/4 of the transcript area (the `[container-type:size]` ancestor),
         so a long stream fills most of the view before it scrolls but never
         outgrows the area — `cqh` tracks the container, not the viewport, so a
         short window shrinks it too. -->
    {@const liveKey = previewKeyForTurn(turn)}
    <div
      class={cn(
        // Mirror the settled body's inter-item spacing: settled items are direct
        // children of the `space-y-1.5` body, but streaming items live one level
        // deeper inside this scroll wrapper, so it must carry the spacing itself
        // — otherwise tool rows sit flush while streaming and gain their gap only
        // once the turn settles.
        "space-y-1.5",
        liveCap ? "max-h-[75cqh] overflow-y-auto" : "overflow-visible",
        liveCap && (liveTopFade[liveKey] ?? false) && LIVE_TOP_FADE,
      )}
      data-testid="turn-live-scroll"
      data-live-region
      {@attach liveScroll(liveKey, () => liveSignalOf(turn))}
    >
      {@render turnItems(turn, false)}
    </div>
    {@render workingFooter(turn)}
  {:else}
    <!-- This branch means the turn is not (streaming && live): it either ended
         or an outcome marker closed a streaming-on-disk turn — settled both ways. -->
    {@render turnItems(turn, true)}
  {/if}
{/snippet}

<!-- Indicator shown above a collapsed body when tool calls / reasoning are
     hidden — the cue a fade can't give. Always visible (it's signalling, not
     chrome) and clickable to expand the whole response. -->
{#snippet hiddenItemsIndicator(key: string, label: string)}
  <button
    type="button"
    data-layout-toggle
    class="text-muted hover:text-fg inline-flex items-center gap-1 text-xs transition-colors"
    data-testid="hidden-items-indicator"
    aria-label={`Show ${label}`}
    onclick={() => toggleKey(projectId, key, compactEnabled)}
  >
    <ChevronRight class="h-3.5 w-3.5" aria-hidden="true" />
    <span>{label}</span>
  </button>
{/snippet}

{#snippet turnStatusLabel(status: AgentTurn["status"])}
  {#if status === "failed"}
    <StatusChip status="failed" />
  {:else if status === "cancelled"}
    <StatusChip status="cancelled" />
  {/if}
{/snippet}

<!-- A fan-out column's terminal status chips (cancelled/failed), from its agent
     turns' own status or an authoritative Outcome marker. Rendered LAST in the
     column body (after the indicator and content) so the collapsed and expanded
     views place the chip identically; an Outcome marker suppresses the turn's own
     chip. -->
{#snippet columnStatusChips(colRows: NonUserRow[], colHasOutcome: boolean)}
  {#each colRows as r (r.key)}
    {#if r.kind === "agent"}
      {#if !colHasOutcome}{@render turnStatusLabel(r.turn.status)}{/if}
    {:else if r.kind === "outcome"}
      {#if r.status === "cancelled"}
        <StatusChip status="cancelled" testid="outcome-cancelled" />
      {:else}
        <StatusChip status="failed" testid="outcome-failed" />
        {#if r.reason}<span class="text-muted text-xs break-words whitespace-pre-line">
            — {r.reason}</span
          >{/if}
      {/if}
    {/if}
    <!-- system_marker rows never enter a fan-out column (no send_id), so they
         have no status chip here. -->
  {/each}
{/snippet}

{#snippet liveTurnControl(onclick: () => void, label: string, testid: string)}
  <button
    type="button"
    class="border-muted/40 text-muted hover:border-status-failed/60 hover:bg-status-failed-soft/70 hover:text-status-failed focus-visible:ring-focus focus-visible:border-status-failed/60 focus-visible:bg-status-failed-soft/70 focus-visible:text-status-failed inline-flex h-[26px] w-[26px] items-center justify-center rounded-full border-[0.5px] transition-colors focus-visible:ring-1 focus-visible:outline-none"
    data-testid={testid}
    aria-label={label}
    {onclick}
  >
    <StopIcon class="size-5" />
  </button>
{/snippet}

{#snippet workingFooter(turn: AgentTurn)}
  {@const rt = runtimes[turn.agent_id]}
  {@const quietSince =
    rt?.quiet_since !== undefined && rt?.in_flight_turn_id === turn.turn_id
      ? rt.quiet_since
      : undefined}
  {@const work = quietSince !== undefined ? quietWork(turn, rt?.open_tasks ?? []) : undefined}
  <div
    class="mt-2 flex min-w-0 items-center gap-2 text-xs {quietSince !== undefined &&
    work === undefined
      ? 'text-warning'
      : 'text-muted'}"
    data-testid="turn-working"
    data-quiet={quietSince !== undefined}
  >
    {#if turn.send_id !== undefined}
      {@const sendId = turn.send_id}
      {@render liveTurnControl(
        () => cancelSend(sendId, [turn.agent_id]),
        `Cancel turn for ${agentName(turn.agent_id)}`,
        "turn-live-control",
      )}
    {/if}
    <!-- The label names the number, so exactly one number is on screen:
         "Working 2m 14s" = working *for* that long (elapsed since turn start);
         once silent past HEARTBEAT_TIMEOUT_MS the word swaps to "No response"
         and the number swaps to the silence counter — still alive on the
         backend, a soft caution, never a failure — and both revert the moment
         activity resumes. A silent agent waiting on a sub-agent, or with work
         handed off to the background, is not a caution: the word names what
         the latest task did ("Sub-agent: …" or "Background: …") with how many
         are open. The silence counter stays beside it, the one exception to a
         single number, because a task left running (a dev server) cannot show
         whether the agent itself has hung. The dots animate; the text never
         does (the words being read must not fade). -->
    {#if work !== undefined && quietSince !== undefined}
      {@const label = `${work.label} (${work.count})`}
      <span class="min-w-0 truncate" title={label} data-testid="turn-background">{label}</span>
      <LoadingDots />
      <span class="tabular-nums" data-testid="turn-quiet-elapsed"
        >{formatDuration(quietElapsedMs(quietSince))}</span
      >
    {:else if quietSince !== undefined}
      <span>No response</span>
      <LoadingDots />
      <span class="tabular-nums" data-testid="turn-quiet-elapsed"
        >{formatDuration(quietElapsedMs(quietSince))}</span
      >
    {:else}
      <span>Working</span>
      <LoadingDots />
      <span class="tabular-nums" data-testid="turn-elapsed"
        >{formatDuration(turnElapsedMs(turn.started_at))}</span
      >
    {/if}
  </div>
{/snippet}

{#snippet queuedFooter(agentId: string, sendId: string, labelTestid: string, controlTestid: string)}
  <div class="text-muted mt-2 flex items-center gap-2 text-xs" data-testid={labelTestid}>
    {@render liveTurnControl(
      () => cancelSend(sendId, [agentId]),
      `Cancel queued send for ${agentName(agentId)}`,
      controlTestid,
    )}
    <span>Queued</span>
    <LoadingDots />
  </div>
{/snippet}

{#snippet previewToggle(key: string, defaultCompact: boolean)}
  {@const compact = isCompact(projectId, key, defaultCompact)}
  {@const label = compact ? "Expand" : "Collapse"}
  <!-- Hover/focus-revealed only — the fade already signals a collapsed message,
       so an always-on control would just be noise. -->
  <button
    type="button"
    data-layout-toggle
    class="text-muted hover:text-fg hover:bg-control-hover inline-flex items-center gap-1 rounded-full border border-transparent px-2 py-0.5 text-xs opacity-0 transition-colors group-hover:opacity-100 group-has-[:focus-visible]:opacity-100"
    data-testid="turn-preview-toggle"
    aria-label={label}
    onclick={() => toggleKey(projectId, key, defaultCompact)}
  >
    <!-- Same expand/collapse glyph as the header control. -->
    <ExpandCollapseIcon expanded={!compact} class="h-3.5 w-3.5" />
    <span>{label}</span>
  </button>
{/snippet}

<!-- Group control for a fan-out: collapses all its response columns when any is
     expanded, else expands them all. Writes per-column overrides (so each column
     can still be toggled individually afterwards) and only touches this group's
     columns. -->
{#snippet fanoutToggleAll(entries: { key: string; defaultCompact: boolean }[])}
  {@const anyExpanded = entries.some((e) => !isCompact(projectId, e.key, e.defaultCompact))}
  {@const keys = entries.map((e) => e.key)}
  {@const label = anyExpanded ? "Collapse all responses above" : "Expand all responses above"}
  <Tooltip {label} side="bottom" reopen="fresh-hover">
    {#snippet trigger(props)}
      <button
        {...props}
        type="button"
        data-layout-toggle
        class={cn(
          META_ICON_BUTTON,
          "shrink-0 opacity-0 group-focus-within/responses:opacity-100 group-hover/responses:opacity-100",
        )}
        data-testid="fanout-preview-toggle-all"
        aria-label={label}
        onclick={() => setManyOverrides(projectId, keys, anyExpanded)}
      >
        <ExpandCollapseIcon expanded={anyExpanded} class="h-4 w-4" />
      </button>
    {/snippet}
  </Tooltip>
{/snippet}

{#snippet messageMeta({
  at,
  copyable = "",
  label = "",
  mt = "mt-1",
  spend = undefined,
  costUsd = undefined,
  model = undefined,
  effort = undefined,
  previewKey = undefined,
  previewDefaultCompact = false,
  messageIdentity = undefined,
}: {
  at: string;
  copyable?: string;
  label?: string;
  mt?: string;
  spend?: AgentTurn["spend"];
  costUsd?: number | null;
  model?: string;
  effort?: string;
  previewKey?: string;
  previewDefaultCompact?: boolean;
  messageIdentity?: MessageIdentity;
})}
  <!-- Two zones on a flex row: cost/overage + expand/collapse toggle pinned LEFT, and
       the hover-revealed model/timestamp/pin/copy pinned RIGHT (`ml-auto`). The gap
       between them collapses first as the row narrows; then the right cluster's
       text wraps (model over timestamp) and truncates with `…`. The toggle and
       copy button are `shrink-0` — never squished. -->
  <div class={`${mt} flex items-center gap-2`} data-testid="message-meta">
    <!-- Left: cost + overage marker, then per-message expand/collapse. The cost
         is always visible; the toggle is hover/focus-revealed (its own opacity),
         so overage stays anchored instead of shifting behind an invisible toggle.
         Two distinct cost gates (no `match harness`): the **cost** shows on
         `spend.real_spend` (the turn cost real money — for subscription Claude
         that's overage, since `total_cost_usd` is otherwise notional); the
         **"using credits" marker** shows on `spend.is_overage` specifically. They
         coincide for Claude, but a future pay-per-use harness would set
         `real_spend` without `is_overage` → cost shows, marker stays hidden. -->
    <div class="flex shrink-0 items-center gap-2">
      {#if spend?.is_overage}
        <Tooltip
          label={spend?.overage_resets_at
            ? `Spending overage credits — window resets ${new Date(spend.overage_resets_at).toLocaleString()}`
            : "Spending overage credits"}
          delayDuration={SUPPLEMENTAL_TOOLTIP_DELAY}
        >
          {#snippet trigger(props)}
            <span {...props} class="text-warning text-xs" data-testid="message-overage"
              >⚡ using credits</span
            >
          {/snippet}
        </Tooltip>
      {/if}
      {#if spend?.real_spend && costUsd != null}
        <span class="text-muted text-xs" data-testid="message-cost">${costUsd.toFixed(4)}</span>
      {/if}
      {#if previewKey !== undefined}
        {@render previewToggle(previewKey, previewDefaultCompact)}
      {/if}
    </div>
    <!-- Right: per-turn model/effort (history — what this turn actually ran on),
         timestamp, pin, and copy. Hover/keyboard-focus-revealed. The text group wraps so a
         narrow column stacks model over timestamp, and each line truncates with
         `…` rather than squishing to more lines; Pin and Copy form a tight,
         non-shrinking action cluster separated from the text metadata. -->
    <div
      class="ml-auto flex min-w-0 items-center gap-2 opacity-0 group-hover:opacity-100 group-has-[:focus-visible]:opacity-100"
      data-testid="message-meta-details"
    >
      <div class="flex min-w-0 items-center gap-2">
        <div class="flex min-w-0 flex-wrap items-center justify-end gap-x-2">
          {#if model || effort}
            <span class="text-muted max-w-full truncate text-xs" data-testid="message-model"
              >{modelWithEffort(model, effort)}</span
            >
          {/if}
          {#if at}
            <Tooltip label={at} delayDuration={SUPPLEMENTAL_TOOLTIP_DELAY} focusable={false}>
              {#snippet trigger(props)}
                <time
                  {...props}
                  class="text-muted max-w-full truncate text-xs"
                  datetime={at}
                  aria-label={at}
                  data-testid="message-time">{formatTime(at)}</time
                >
              {/snippet}
            </Tooltip>
          {/if}
        </div>
      </div>
      <div class="flex shrink-0 items-center gap-0" data-testid="message-meta-actions">
        {#if messageIdentity?.kind === "pinnable" && pinsLoaded(projectId)}
          {@const pinnableIdentity = messageIdentity as PinnableMessageIdentity}
          {@const pinned = isMessagePinned(projectId, pinnableIdentity)}
          <!-- A layout toggle: pinning an older collapsed message expands it, so
               the clicked button must hold its place like any expand control.
               Unpinning collapses nothing under the click (see
               `retainedExpandedKeys`). -->
          <Tooltip
            label={pinned ? "Unpin message" : "Pin message"}
            side="bottom"
            reopen="fresh-hover"
          >
            {#snippet trigger(props)}
              <button
                {...props}
                type="button"
                class={cn(META_ICON_BUTTON, "shrink-0", pinned && "text-accent")}
                aria-label={pinned ? "Unpin message" : "Pin message"}
                aria-pressed={pinned}
                data-testid="message-pin"
                data-layout-toggle
                onclick={() => toggleMessagePin(projectId, pinnableIdentity)}
              >
                <Pin size={15} fill={pinned ? "currentColor" : "none"} aria-hidden="true" />
              </button>
            {/snippet}
          </Tooltip>
        {:else if messageIdentity !== undefined}
          {@const unavailableReason =
            messageIdentity.kind === "unsupported"
              ? messageIdentity.reason
              : pinsUnavailableReason(projectId)}
          <Tooltip label={unavailableReason} side="bottom">
            {#snippet trigger(props)}
              <span
                {...props}
                class={cn(META_ICON_BUTTON, "text-muted/50 shrink-0")}
                role="button"
                aria-label={unavailableReason}
                aria-disabled="true"
                tabindex="0"
                data-testid="message-pin-unavailable"
              >
                <Pin size={15} aria-hidden="true" />
              </span>
            {/snippet}
          </Tooltip>
        {/if}
        {#if copyable}
          <span class="shrink-0">
            <CopyButton text={copyable} {label} testid="message-copy" />
          </span>
        {/if}
      </div>
    </div>
  </div>
{/snippet}

{#snippet userBody(row: Extract<UnifiedRow, { kind: "user" }>)}
  <UserMessageBody {row} />
{/snippet}

{#snippet userMessage(row: Extract<UnifiedRow, { kind: "user" }>)}
  {@const key = userPreviewKey(row.key)}
  {@const defaultCompact = defaultCompactFor(key)}
  {@const compact = isCompact(projectId, key, defaultCompact)}
  <!-- A user message has nothing hidden behind a collapse — only height — so it
       gets a toggle only when its text actually overflows the clip. -->
  {@const showToggle = clipOverflow[key] ?? false}
  <!-- Forward treatment: only the forwarded *blocks* get a style-only band (see
       `userBody`), so the user's own typed text isn't visually claimed as
       forwarded; the body renders VERBATIM (sentinels intact). `data-forwarded`
       (derived from the body's canonical sentinel, so durable across reload)
       marks the turn for tests/hooks. A dispatched forward is always complete —
       a source with no forwardable text blocks the send at the backend
       (`ForwardOutcome`), so there is no partial-forward state to caption. -->
  {@const forwarded = FORWARD_SENTINEL.test(row.text)}
  <div
    class="group min-w-0 flex-1"
    data-testid="turn"
    data-role="user"
    data-forwarded={forwarded}
    data-preview-key={key}
  >
    <div class="bg-focus-soft w-full max-w-full overflow-hidden rounded-xl px-4 py-2">
      <!-- Clip wraps the content inside the bubble (not the bubble itself), and
           mounts only while compact. Expanded, `measureUnclipped` answers the same
           question against the cap, so a long prompt always has a toggle (see
           `clipOverflow` for why the swap keeps the last measurement). -->
      {#if compact}
        <div
          class="overflow-hidden"
          style={previewClipStyle(key)}
          use:measureClip={key}
          data-testid="preview-clip"
        >
          {@render userBody(row)}
        </div>
      {:else}
        <div use:measureUnclipped={key}>
          {@render userBody(row)}
        </div>
      {/if}
    </div>
    {@render messageMeta({
      at: row.at,
      copyable: row.text,
      label: "Copy message",
      previewKey: showToggle ? key : undefined,
      previewDefaultCompact: defaultCompact,
      messageIdentity: messageIdentityForRow(row),
    })}
  </div>
{/snippet}

{#snippet outcomeRow(row: Extract<UnifiedRow, { kind: "outcome" }>)}
  {@const harness = agentById[row.agent_id]?.harness}
  <div
    class="group space-y-1.5"
    data-testid="turn-outcome"
    data-role="agent"
    data-status={row.status}
  >
    <div class="flex items-center gap-2 text-xs font-semibold tracking-wide uppercase">
      <span class="text-fg" data-testid="turn-agent-name">{agentName(row.agent_id)}</span>
      {#if harness}<HarnessIcon {harness} testid="turn-harness-icon" />{:else}<Badge>?</Badge>{/if}
    </div>
    <div class="border-l-[0.5px] pl-3" style:border-left-color={agentBorderColor(row.agent_id)}>
      {#if row.status === "cancelled"}
        <StatusChip status="cancelled" testid="outcome-cancelled" />
      {:else}
        <StatusChip status="failed" testid="outcome-failed" />
        {#if row.reason}<span class="text-muted text-xs break-words whitespace-pre-line">
            — {row.reason}</span
          >{/if}
      {/if}
    </div>
    {@render messageMeta({ at: row.at, mt: "mt-2.5" })}
  </div>
{/snippet}

{#snippet queuedRow(agentId: string, sendId: string)}
  <div class="space-y-1.5" data-testid="turn" data-role="agent">
    <div class="flex items-center gap-2 text-xs font-semibold tracking-wide uppercase">
      <span class="text-fg" data-testid="turn-agent-name">{agentName(agentId)}</span>
      {#if agentById[agentId]?.harness}
        <HarnessIcon harness={agentById[agentId]!.harness} testid="turn-harness-icon" />
      {/if}
    </div>
    <div class="border-l-[0.5px] pl-3" style:border-left-color={agentBorderColor(agentId)}>
      {@render queuedFooter(agentId, sendId, "turn-queued", "turn-live-control")}
    </div>
  </div>
{/snippet}

<!-- A held cross-agent forward: the prompt name (if this hold is a prompt
     forward — its body is never pre-composed, so the name is the only content
     available while it waits), the user's typed body (verbatim, if any), and a
     "waiting for {sources}…" footer — distinct copy from a busy recipient's
     "Queued…" — with a cancel control. Cancelling fires `cancel_forward`; the
     compose bar's awaiting `forward_message` then resolves cancelled, removes
     this entry, and restores the composer (text + source chips). -->
{#snippet heldForwardRow(held: HeldForward)}
  {@const sourceNames = held.sources.map((s) => forwardSourceLabel(s, projectId)).join(", ")}
  <div class="group min-w-0 flex-1" data-testid="held-forward" data-forward-id={held.forwardId}>
    {#if held.promptName !== undefined}
      <div class="text-fg text-sm font-medium" data-testid="held-forward-prompt-name">
        {held.promptName}
      </div>
    {/if}
    {#if held.body.trim() !== ""}
      <div
        class="border-accent/60 bg-focus-soft w-full max-w-full overflow-hidden rounded-xl border-l-2 px-4 py-2"
      >
        <Markdown text={held.body} />
      </div>
    {/if}
    <div class="text-muted mt-2 flex items-center gap-2 text-xs" data-testid="held-forward-waiting">
      {@render liveTurnControl(
        () => void cancelForward(held.forwardId),
        `Cancel forward (waiting for ${sourceNames})`,
        "held-forward-cancel",
      )}
      <!-- Names only the sources being waited on — the recipient is implicit
           (this row renders in the recipient's own pane, under the forwarded
           message body). -->
      <span>↪ waiting for {sourceNames}</span>
      <LoadingDots />
    </div>
  </div>
{/snippet}

<!-- A queued compaction: accepted by the backend, not started. It has no turn
     and no prompt above it, so it stands alone rather than hanging under a user
     message the way a queued *send* does. Cancelling fires `cancel_send` with
     the entry's own id — the backend drops it and emits `message_cancelled`,
     which removes the pending entry and (decision 8) appends no row. -->
{#snippet queuedCompactionRow(row: Extract<UnifiedRow, { kind: "queued_compaction" }>)}
  <div class="space-y-1.5" data-testid="turn" data-role="agent">
    <div class="flex items-center gap-2 text-xs font-semibold tracking-wide uppercase">
      <span class="text-fg" data-testid="turn-agent-name">{agentName(row.agent_id)}</span>
      {#if agentById[row.agent_id]?.harness}
        <HarnessIcon harness={agentById[row.agent_id]!.harness} testid="turn-harness-icon" />
      {/if}
    </div>
    <div class="border-l-[0.5px] pl-3" style:border-left-color={agentBorderColor(row.agent_id)}>
      <div class="text-muted mt-2 flex items-center gap-2 text-xs" data-testid="compaction-queued">
        {@render liveTurnControl(
          () => cancelSend(row.cancel_send_id, [row.agent_id]),
          `Cancel queued compaction for ${agentName(row.agent_id)}`,
          "compaction-queued-cancel",
        )}
        <span>Compaction queued</span>
        <LoadingDots />
      </div>
    </div>
  </div>
{/snippet}

<!-- A compaction that ran (or is running): the action row, never an empty
     response. It keeps the agent header so attribution matches every other row
     in a multi-agent transcript, and renders ungrouped — there is no prompt. -->
{#snippet compactionTurnRow(turn: AgentTurn)}
  <!-- `group` is what `messageMeta` reveals its details on — without it the
       model and timestamp render but can never be shown, by hover or by
       keyboard focus. -->
  <div class="group space-y-1.5" data-testid="turn" data-role="agent">
    <div class="flex items-center gap-2 text-xs font-semibold tracking-wide uppercase">
      <span class="text-fg" data-testid="turn-agent-name">{agentName(turn.agent_id)}</span>
      {#if agentById[turn.agent_id]?.harness}
        <HarnessIcon harness={agentById[turn.agent_id]!.harness} testid="turn-harness-icon" />
      {/if}
    </div>
    <div class="border-l-[0.5px] pl-3" style:border-left-color={agentBorderColor(turn.agent_id)}>
      <CompactionTurn
        status={turn.status}
        before={turn.usage?.context_input_tokens ?? undefined}
        after={turn.usage?.context_tokens_after_turn ?? undefined}
        error={turn.error}
      />
      {#if turn.status === "streaming"}
        <!-- The same send-scoped cancel every running turn gets. Without it the
             only way to stop a compaction is "Stop agent", which also discards
             everything else queued for that agent — decision 1 makes a
             compaction cancellable on its own terms. -->
        {@render workingFooter(turn)}
      {:else}
        <!-- A compaction bills like any other turn, so an overage one has to
             show its cost here; the accepted limitation is that cost is lost
             after a restart, not that it never appears. -->
        {@render messageMeta({
          at: turn.started_at,
          spend: turn.spend,
          costUsd: turn.usage?.total_cost_usd,
          model: modelOf(turn),
          effort: effortOf(turn),
        })}
      {/if}
    </div>
  </div>
{/snippet}

{#snippet agentRow(row: Extract<UnifiedRow, { kind: "agent" }>)}
  {@const turn = row.turn}
  {@const harness = agentById[turn.agent_id]?.harness}
  {@const copyable = copyTextOf(turn, agentCopy.mode)}
  <!-- A non-completed Outcome marker (rendered as a sibling `outcomeRow`) is
       authoritative for this turn's status, mirroring the fan-out column. When
       present, suppress the turn's own status chip and the live footer so a
       cancelled-mid turn doesn't reopen with a phantom spinner (Claude
       `streaming`) or a contradictory `failed` chip (Codex/Antigravity). -->
  {@const ownedByOutcome = hasOutcomeFor(turn)}
  <!-- Compact preview applies to any terminal response with content (complete,
       failed, cancelled, or dangling streaming-on-disk closed by a marker). Only
       a genuinely-live streaming turn is excluded — it uses the live-streaming cap. -->
  {@const previewEligible = isCollapsibleResponse(turn)}
  {@const key = agentPreviewKey(turn.turn_id)}
  {@const expandedResponse = expandedByDefaultKeys.has(key)}
  {@const defaultCompact = defaultCompactFor(key)}
  {@const compact = previewEligible && isCompact(projectId, key, defaultCompact)}
  {@const showToggle = previewEligible && responseHasMore(turn, key, expandedResponse)}
  <div class="group space-y-1.5" data-testid="turn" data-role="agent" data-preview-key={key}>
    <div class="flex items-center gap-2 text-xs font-semibold tracking-wide uppercase">
      <span class="text-fg" data-testid="turn-agent-name">{agentName(turn.agent_id)}</span>
      {#if harness}<HarnessIcon {harness} testid="turn-harness-icon" />{:else}<Badge>?</Badge>{/if}
    </div>
    <div
      class="space-y-1.5 border-l-[0.5px] pl-3"
      style:border-left-color={agentBorderColor(turn.agent_id)}
    >
      {#if compact}
        {@const hiddenLabel = hiddenItemsLabel(turn)}
        {#if hiddenLabel}{@render hiddenItemsIndicator(key, hiddenLabel)}{/if}
        {#if expandedResponse}
          <div
            class="overflow-hidden"
            style={previewClipStyle(key)}
            use:measureClip={key}
            data-testid="preview-clip"
          >
            {@render turnBody(turn, false, "final")}
          </div>
        {:else}
          <div
            class="space-y-1.5 overflow-hidden"
            style={previewClipStyle(key)}
            use:measureClip={key}
            data-testid="preview-clip"
          >
            {@render turnBody(turn, false, "answer")}
          </div>
        {/if}
      {:else if previewEligible}
        <!-- Measured against the cap so a long reply offers a collapse toggle.
             Every finished reply takes this branch, recent or not: branching on
             recency would remount the body when a reply ages out, closing any
             tool call or reasoning the user had opened. Not while live — a
             streaming turn has no collapsed view. -->
        <div class="space-y-1.5" use:measureUnclipped={key}>
          {@render turnBody(turn, !ownedByOutcome, "full", false)}
        </div>
      {:else}
        {@render turnBody(turn, !ownedByOutcome, "full", false)}
      {/if}
      <!-- Terminal status chip last (after the indicator and the body), so the
           collapsed and expanded views agree. Outside any height clip → always
           visible. Suppressed when an Outcome marker owns the status. -->
      {#if !ownedByOutcome}{@render turnStatusLabel(turn.status)}{/if}
    </div>
    {@render messageMeta({
      at: turn.started_at,
      copyable,
      label: "Copy message",
      spend: turn.spend,
      costUsd: turn.usage?.total_cost_usd,
      model: modelOf(turn),
      effort: effortOf(turn),
      previewKey: showToggle ? key : undefined,
      previewDefaultCompact: defaultCompact,
      messageIdentity: messageIdentityForRow(row, agentById[turn.agent_id]?.harness),
    })}
  </div>
{/snippet}

<!-- An agent-scoped inter-turn marker (compaction). Attributed to its agent (name
     + harness icon + the agent's lane border), then rendered as a collapsed row
     in the same grammar as tool calls and thinking — the recap is a large
     verbatim harness block the user rarely needs expanded. NOT a project-wide
     centered divider — in a multi-agent project that would misread as "the
     project compacted" and sever the per-agent lanes. -->
{#snippet systemMarkerRow(row: Extract<UnifiedRow, { kind: "system_marker" }>)}
  {@const harness = agentById[row.agent_id]?.harness}
  <div
    class="group space-y-1.5"
    data-testid="system-marker"
    data-role="agent"
    data-agent-id={row.agent_id}
  >
    <div class="flex items-center gap-2 text-xs font-semibold tracking-wide uppercase">
      <span class="text-fg" data-testid="turn-agent-name">{agentName(row.agent_id)}</span>
      {#if harness}<HarnessIcon {harness} testid="turn-harness-icon" />{/if}
    </div>
    <div class="border-l-[0.5px] pl-3" style:border-left-color={agentBorderColor(row.agent_id)}>
      {#if row.marker.marker_kind === "compaction"}
        <CompactionMarker summary={row.marker.summary} />
      {:else if row.marker.marker_kind === "slash_command"}
        <!-- A state-changing slash command the harness ran (e.g. `/compact`).
             Shown so the user sees it happened; carries no correlating content. -->
        <div
          class="text-muted flex items-center gap-1.5 text-[10px] font-semibold tracking-wide uppercase"
          data-testid="slash-command-marker"
        >
          Ran <span class="font-mono normal-case">{row.marker.command}</span>
        </div>
      {:else if row.marker.marker_kind === "inherited_history_unavailable"}
        <!-- A Codex fork whose earlier conversation couldn't be loaded. Sits at
             the fork's creation time, just above its own turns, so the gap is
             explained where it is. -->
        {@const notice = inheritedHistoryNotice(row.marker.reason)}
        <div class="space-y-1 text-xs" data-testid="inherited-history-marker">
          <div class="text-warning font-semibold">{notice.title}</div>
          <p class="text-muted">{notice.detail}</p>
          {#if row.marker.rollout_id}
            <p class="text-muted" data-testid="inherited-history-session">
              Codex session <span class="font-mono">{row.marker.rollout_id}</span>
            </p>
          {/if}
        </div>
      {/if}
      <!-- Unknown marker_kind: render nothing (degrade gracefully on a future
           variant this build doesn't model). -->
    </div>
    <!-- Same hover-revealed timestamp + copy as every other row (copies the
         verbatim recap). Also restores the inter-row spacing the bare disclosure
         lost. -->
    {@render messageMeta({ at: row.at, ...markerCopy(row.marker), mt: "mt-2.5" })}
  </div>
{/snippet}

<!-- `overflow-anchor: none`: see the scroll-behaviour comment above `container`. -->
<div
  bind:this={container}
  onscroll={() => syncPin("scroll")}
  data-testid="unified-transcript"
  class="bg-transcript [container-type:size] flex-1 overflow-y-auto px-8 py-4 [overflow-anchor:none]"
>
  {#if loadStatus === "loading" && rows.length === 0}
    <!-- Same centered spinner+title presentation as the project-loading
         EmptyState, so the two sequential loading states the user sees on a
         project switch don't jump between screen regions. -->
    <div
      class="flex h-full flex-col items-center justify-center gap-3 text-center"
      data-testid="transcript-loading"
    >
      <Spinner class="h-8 w-8" />
      <p class="text-muted text-sm">Loading history…</p>
    </div>
  {:else if loadStatus === "loading"}
    <!-- Rows are already on screen (this session's live turns, or the view a
         project Retry keeps while it rereads) — a small note above them, not a
         centered takeover over visible content. -->
    <p class="text-muted mb-3 text-xs italic" data-testid="transcript-loading">Loading history…</p>
  {:else if loadStatus === "failed"}
    {@render failureBanner(
      "transcript-load-failed",
      "Couldn't load this project's conversation history.",
      onRetryLoad,
      () =>
        openDetails(
          "Couldn't load conversation history",
          "The project's conversation history failed to load. The exact error is below — copy it into a bug report.",
          loadError ?? "No error detail was reported.",
        ),
      projectHistoryRetryBlock(projectId),
    )}
  {/if}

  <!-- Per-agent history failures: pinned chrome (not interleaved turns), one
       per failing roster agent. A failed agent contributes no turns to anchor
       against, so this lives at the top of the stream where the user is looking
       rather than mid-conversation. -->
  {#each failedAgents as agent (agent.id)}
    {@render failureBanner(
      "agent-hydration-failed",
      `Couldn't load ${agent.name}'s history.`,
      () => void retryAgentHistory(agent.id),
      () =>
        openDetails(
          `Couldn't load ${agent.name}'s history`,
          "This agent's history failed to load. The exact error is below — copy it into a bug report.",
          runtimes[agent.id]?.hydration_error ?? "No error detail was reported.",
        ),
      historyRetryBlock(agent),
    )}
  {/each}

  {#each unsubscribedAgents as agent (agent.id)}
    {@render failureBanner(
      "agent-listener-failed",
      `Not receiving updates from ${agent.name}.`,
      () => void retryAgentSubscription(agent),
      () =>
        openDetails(
          `Not receiving updates from ${agent.name}`,
          "This agent exists and its history is intact, but Switchboard couldn't subscribe to its live updates — anything it says won't appear until this succeeds. The exact error is below.",
          runtimes[agent.id]?.listener_error ?? "No error detail was reported.",
        ),
    )}
  {/each}

  <!-- Pending branches: same pinned-chrome treatment as a failed load, and for
       the same reason — the agent contributes no turns to anchor a mid-stream
       note against, so the cue belongs where the user is already looking. -->
  {#each branchingAgents as agent (agent.id)}
    {@const source = branchSource(agent)}
    <div
      data-testid="fork-pending-history"
      class="border-border bg-panel text-muted mb-3 flex items-center gap-2 rounded-md border px-3 py-2 text-xs"
    >
      <svg
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="2"
        stroke-linecap="round"
        stroke-linejoin="round"
        class="size-3.5 shrink-0"
        aria-hidden="true"
      >
        <line x1="6" y1="3" x2="6" y2="15" />
        <circle cx="18" cy="6" r="3" />
        <circle cx="6" cy="18" r="3" />
        <path d="M18 9a9 9 0 0 1-9 9" />
      </svg>
      <!-- Deliberately not "once this turn completes": the cue also persists
           after a failed or cancelled first turn, when nothing is running and the
           branch is waiting on the next reply that succeeds. -->
      <span>
        <span class="text-fg font-medium">{agent.name}</span>
        {#if source}
          branched from <span class="text-fg font-medium">{source.name}</span> —
        {:else}
          is a branch —
        {/if}
        it inherits that conversation's context, and the earlier messages appear here once it completes
        a reply.
      </span>
    </div>
  {/each}

  {#if rows.length === 0 && loadStatus === "complete" && failedAgents.length === 0 && branchingAgents.length === 0}
    {#if showOnboarding}
      <!-- Orientation block for a blank project. Leads with the mental model
           (agents are isolated conversations; this view merges them) because
           that's the part of the product a chat-shaped UI actively miscues,
           then the three verbs (send, fan out, forward). Self-dismissing: it
           vanishes with the first rendered row, so no persistence needed. -->
      {#snippet kbd(text: string)}
        <kbd
          class="border-border bg-panel text-fg rounded border px-1 py-px font-mono text-[10px] whitespace-nowrap"
          >{text}</kbd
        >
      {/snippet}
      <!-- External authoring-guide link. Shows the full URL (not a pretty
           label) on purpose: the intended use is pasting it into a message so
           an agent can fetch the guide, so the raw string is the payload. -->
      {#snippet guideLink(url: string)}
        <button
          type="button"
          class="text-accent text-left break-all hover:underline"
          onclick={() =>
            void openExternalUrl(url).catch((err: unknown) => {
              console.error("[switchboard] open link failed", err);
            })}
        >
          {url}
        </button>
      {/snippet}
      <div
        class="mx-auto flex w-full max-w-xl flex-col gap-5 px-4 py-8"
        data-testid="transcript-onboarding"
      >
        <div class="flex flex-col gap-1">
          <p class="text-fg text-sm font-semibold">How this project works</p>
          <p class="text-muted text-xs leading-5">
            Each agent is one of the coding CLIs already installed on your machine — Switchboard
            runs it for you, using your existing login and configuration. The CLIs do the actual
            work; Switchboard is the window onto them.
          </p>
        </div>
        <div
          role="note"
          aria-labelledby={approvalWarningTitleId}
          class="border-warning/30 bg-warning-soft flex gap-3 rounded-md border px-3 py-2.5"
          data-testid="transcript-onboarding-approval-warning"
        >
          <TriangleAlert
            size={16}
            strokeWidth={1.8}
            aria-hidden="true"
            class="text-warning mt-0.5 shrink-0"
          />
          <div class="flex min-w-0 flex-col gap-0.5">
            <p id={approvalWarningTitleId} class="text-fg text-xs font-medium">
              Agents run without approval prompts
            </p>
            <p class="text-fg text-xs leading-5">
              Agents run commands and change files without asking you first. Switchboard starts each
              CLI with its approval prompts off, and Codex with its sandbox off too.
            </p>
          </div>
        </div>
        <ul class="flex flex-col gap-4">
          <li class="flex gap-3">
            <MessagesSquare
              size={16}
              strokeWidth={1.8}
              aria-hidden="true"
              class="text-muted mt-0.5 shrink-0"
            />
            <div class="flex min-w-0 flex-col gap-0.5">
              <p class="text-fg text-xs font-medium">Each agent is its own conversation</p>
              <p class="text-muted text-xs leading-5">
                Every agent's CLI session keeps its own private history and context window, just
                like a session in your terminal. An agent only ever sees the messages you send
                <em>it</em> — never what you send the others. What you're reading in this unified view
                is all of those conversations merged together, with every reply labeled by the agent it
                came from.
              </p>
            </div>
          </li>
          <li class="flex gap-3">
            <Columns2
              size={16}
              strokeWidth={1.8}
              aria-hidden="true"
              class="text-muted mt-0.5 shrink-0"
            />
            <div class="flex min-w-0 flex-col gap-0.5">
              <p class="text-fg text-xs font-medium">Split the view into panes</p>
              <p class="text-muted text-xs leading-5">
                By default, every agent shares this unified view. Panes let you regroup it: each
                pane shows only the agents you place in it, side by side with the others. Add a pane
                with the + button in the title bar, or move an agent into its own pane from its ⋯
                menu in the agents sidebar. Panes change only what you see — a message still goes to
                whichever agents you select.
              </p>
            </div>
          </li>
          <li class="flex gap-3">
            <Send
              size={16}
              strokeWidth={1.8}
              aria-hidden="true"
              class="text-muted mt-0.5 shrink-0"
            />
            <div class="flex min-w-0 flex-col gap-0.5">
              <p class="text-fg text-xs font-medium">Pick recipients, then send</p>
              <p class="text-muted text-xs leading-5">
                A message goes only to the agents selected in the <span class="text-fg font-medium"
                  >To</span
                >
                row — click the chips, press {@render kbd(`${shortcut("mod", "1")}–9`)}, or type
                {@render kbd("@name")}. Idle agents start immediately; busy agents queue the message
                and run it when they finish.
              </p>
            </div>
          </li>
          <li class="flex gap-3">
            <!-- Custom fan-out glyph (one stem splitting into three branches,
                 flowing left to right) — Lucide has no one-to-many icon that
                 isn't a node graph. Drawn in Lucide's stroke style so it sits
                 flush with the sibling icons. -->
            <svg
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              stroke-width="1.8"
              stroke-linecap="round"
              stroke-linejoin="round"
              aria-hidden="true"
              class="text-muted mt-0.5 h-4 w-4 shrink-0"
            >
              <path d="M3 12h6" />
              <path d="M9 12c4 0 4-7 12-7" />
              <path d="M9 12h12" />
              <path d="M9 12c4 0 4 7 12 7" />
            </svg>
            <div class="flex min-w-0 flex-col gap-0.5">
              <p class="text-fg text-xs font-medium">Send to several agents at once</p>
              <p class="text-muted text-xs leading-5">
                Select several recipients and send once — the same message is sent to each agent,
                and each works on it independently in its own conversation. Use it to compare
                different approaches to one task, or to put several agents on the same job in
                parallel — for example, multiple reviewers each examining the same change. The
                replies render side by side under your message.
              </p>
            </div>
          </li>
          <li class="flex gap-3">
            <CornerUpRight
              size={16}
              strokeWidth={1.8}
              aria-hidden="true"
              class="text-muted mt-0.5 shrink-0"
            />
            <div class="flex min-w-0 flex-col gap-0.5">
              <p class="text-fg text-xs font-medium">Relay with Forward</p>
              <p class="text-muted text-xs leading-5">
                <span class="text-fg font-medium">↪ Forward</span> sends an agent's latest reply to other
                agents — for example, have one CLI review another's plan. If the source agent is still
                working, the forward waits and delivers automatically when it finishes.
              </p>
            </div>
          </li>
          <li class="flex gap-3">
            <SquareSlash
              size={16}
              strokeWidth={1.8}
              aria-hidden="true"
              class="text-muted mt-0.5 shrink-0"
            />
            <div class="flex min-w-0 flex-col gap-0.5">
              <p class="text-fg text-xs font-medium">Reuse saved prompts</p>
              <p class="text-muted text-xs leading-5">
                Type {@render kbd("/")} in an empty message box — or click
                <span class="text-fg font-medium">Prompt</span> — to insert a saved prompt: a
                reusable message template with fill-in fields, for anything you find yourself
                retyping. Prompts are markdown files in a folder shared across all your projects —
                open it with "Open local prompts folder…" in the Prompt menu. You can also pull
                prompts from remote MCP servers (e.g. a hosted prompt library): add them under
                "Prompt servers (MCP)" in Settings. An agent can write a local one for you; point it
                at the authoring guide:
                {@render guideLink(
                  "https://github.com/shane-kercheval/switchboard/blob/main/docs/agent-instructions/prompts.md",
                )}
              </p>
            </div>
          </li>
          <li class="flex gap-3">
            <Workflow
              size={16}
              strokeWidth={1.8}
              aria-hidden="true"
              class="text-muted mt-0.5 shrink-0"
            />
            <div class="flex min-w-0 flex-col gap-0.5">
              <p class="text-fg text-xs font-medium">Automate with workflows</p>
              <p class="text-muted text-xs leading-5">
                Click <span class="text-fg font-medium">Workflow</span> to run a multi-step sequence
                over your agents — sends, forwards from one agent to another, and pauses for your
                review, defined in a YAML file. Workflow files live in a folder shared across all
                your projects — open it with "Open local workflows folder…" in the Workflow menu.
                The best way to create one is to have an agent write it for you; point it at the
                authoring guide:
                {@render guideLink(WORKFLOW_AUTHORING_GUIDE_URL)}
              </p>
            </div>
          </li>
        </ul>
      </div>
    {:else}
      <p class="text-muted text-sm">No messages yet. Type a prompt below.</p>
    {/if}
  {/if}

  <!-- Upward-reveal sentinel: older history exists above the window. Kept OUTSIDE
       `content` so `captureAnchor`'s `content.children` scan never anchors on it. -->
  {#if firstVisibleIndex > 0}
    <div
      bind:this={revealSentinel}
      data-testid="reveal-sentinel"
      class="text-muted flex items-center justify-center gap-2 py-3 text-xs"
    >
      {#if revealing}<Spinner class="h-4 w-4" />{/if}
      <span>Earlier messages</span>
    </div>
  {/if}

  <div bind:this={content} class="space-y-5">
    {#each visibleBlocks as block (block.kind === "fanout" ? block.key : block.row.key)}
      <!-- data-block-key: the navigator jump's DOM handle — after the window
           re-pins to mount an off-window target, the jump finds the block by
           key to scroll it to the top. -->
      <div data-testid="transcript-block" data-block-key={blockKey(block)}>
        {#if block.kind === "row"}
          {#if block.row.kind === "user"}
            {@render userMessage(block.row)}
            {#if block.row.send_id !== undefined && block.row.agent_ids.length === 1 && queuedSendIds.has(block.row.send_id)}
              {@render queuedRow(block.row.agent_ids[0]!, block.row.send_id)}
            {/if}
          {:else if block.row.kind === "outcome"}
            {@render outcomeRow(block.row)}
          {:else if block.row.kind === "system_marker"}
            {@render systemMarkerRow(block.row)}
          {:else if block.row.kind === "queued_compaction"}
            {@render queuedCompactionRow(block.row)}
          {:else if block.row.turn.kind === "compaction"}
            {@render compactionTurnRow(block.row.turn)}
          {:else}
            {@render agentRow(block.row)}
          {/if}
        {:else}
          {@const fanoutEntries = block.columns
            .filter((col) => isCollapsibleColumn(col.rows))
            .map((col) => {
              const key = fanoutPreviewKey(block.send_id, col.agent_id);
              return { key, defaultCompact: defaultCompactFor(key) };
            })}
          {@const fanoutCopyable = fanoutText(block.columns)}
          {@const fanoutLiveCap = !block.columns.some((col) => {
            const state = columnState(col.rows);
            return state !== "queued" && state !== "streaming";
          })}
          <div class="space-y-4" data-testid="fanout-group">
            {@render userMessage(block.user)}
            <!-- The group control lives with the responses (not the user prompt)
               and shares a named hover scope with them, so it reveals when the
               responses are hovered and the user message's own hover chrome
               stays independent. -->
            <div class="group/responses space-y-2">
              <!-- Side-by-side on wide viewports; stacks vertically below `lg`. -->
              <div
                class="grid gap-4"
                style:grid-template-columns={`repeat(${block.columns.length}, minmax(0, 1fr))`}
              >
                {#each block.columns as col (col.agent_id)}
                  {@const state = columnState(col.rows)}
                  {@const harness = agentById[col.agent_id]?.harness}
                  {@const colCopyable = columnText(col.rows)}
                  <!-- A non-completed Outcome marker is authoritative for the
                   column's status and renders its own chip below; suppress the
                   turn's own status chip so a cancelled-mid turn the harness
                   persisted as `failed` doesn't show a contradictory `failed`
                   chip alongside the marker's `cancelled` (nor a redundant
                   doubled `failed`). Safe per the single-(send_id, agent_id)
                   column invariant. -->
                  {@const colHasOutcome = col.rows.some((r) => r.kind === "outcome")}
                  {@const colKey = fanoutPreviewKey(block.send_id, col.agent_id)}
                  {@const colEligible = isCollapsibleColumn(col.rows)}
                  {@const colExpandedResponse = expandedByDefaultKeys.has(colKey)}
                  {@const colDefaultCompact = defaultCompactFor(colKey)}
                  {@const colCompact =
                    colEligible && isCompact(projectId, colKey, colDefaultCompact)}
                  {@const colShowToggle =
                    colEligible &&
                    col.rows.some(
                      (r) =>
                        r.kind === "agent" && responseHasMore(r.turn, colKey, colExpandedResponse),
                    )}
                  <div
                    class="group space-y-1.5"
                    data-testid="fanout-column"
                    data-role="agent"
                    data-agent-id={col.agent_id}
                    data-preview-key={colKey}
                    data-state={state}
                  >
                    <div
                      class="flex items-center gap-2 text-xs font-semibold tracking-wide uppercase"
                    >
                      <span class="text-fg" data-testid="turn-agent-name"
                        >{agentName(col.agent_id)}</span
                      >
                      {#if harness}<HarnessIcon {harness} />{/if}
                    </div>
                    <div
                      class="space-y-1.5 border-l-[0.5px] pl-3"
                      style:border-left-color={agentBorderColor(col.agent_id)}
                    >
                      {#if state === "queued"}
                        {@render queuedFooter(
                          col.agent_id,
                          block.send_id,
                          "fanout-queued",
                          "fanout-card-cancel",
                        )}
                      {/if}
                      {#if colCompact}
                        {@const colHiddenLabel = columnHiddenLabel(col.rows)}
                        {#if colHiddenLabel}
                          {@render hiddenItemsIndicator(colKey, colHiddenLabel)}
                        {/if}
                        {#if colExpandedResponse}
                          <div
                            class="space-y-1.5 overflow-hidden"
                            style={previewClipStyle(colKey)}
                            use:measureClip={colKey}
                            data-testid="preview-clip"
                          >
                            {#each col.rows as r (r.key)}
                              {#if r.kind === "agent"}{@render turnBody(
                                  r.turn,
                                  false,
                                  "final",
                                )}{/if}
                            {/each}
                          </div>
                        {:else}
                          <div
                            class="space-y-1.5 overflow-hidden"
                            style={previewClipStyle(colKey)}
                            use:measureClip={colKey}
                            data-testid="preview-clip"
                          >
                            {#each col.rows as r (r.key)}
                              {#if r.kind === "agent"}{@render turnBody(
                                  r.turn,
                                  false,
                                  "answer",
                                )}{/if}
                            {/each}
                          </div>
                        {/if}
                        <!-- Status chip(s) last (after the indicator + body), and
                           outside the clip so a collapsed terminal column keeps
                           its outcome signal — matching the expanded order. -->
                        {@render columnStatusChips(col.rows, colHasOutcome)}
                      {:else if colEligible}
                        <!-- Measured against the cap for the collapse toggle, for
                             every finished column — see the standalone reply. -->
                        <div class="space-y-1.5" use:measureUnclipped={colKey}>
                          {#each col.rows as r (r.key)}
                            {#if r.kind === "agent"}{@render turnBody(
                                r.turn,
                                false,
                                "full",
                                fanoutLiveCap,
                              )}{/if}
                          {/each}
                        </div>
                        {@render columnStatusChips(col.rows, colHasOutcome)}
                      {:else}
                        {#each col.rows as r (r.key)}
                          {#if r.kind === "agent"}{@render turnBody(
                              r.turn,
                              state === "streaming",
                              "full",
                              fanoutLiveCap,
                            )}{/if}
                        {/each}
                        {@render columnStatusChips(col.rows, colHasOutcome)}
                      {/if}
                    </div>
                    {@render messageMeta({
                      at: columnAt(col.rows),
                      copyable: colCopyable,
                      label: `Copy ${agentName(col.agent_id)}'s message`,
                      model: columnModel(col.rows),
                      effort: columnEffort(col.rows),
                      previewKey: colShowToggle ? colKey : undefined,
                      previewDefaultCompact: colDefaultCompact,
                      messageIdentity: columnMessageIdentity(col.rows),
                    })}
                  </div>
                {/each}
              </div>
              {#if fanoutEntries.length > 0 || fanoutCopyable.length > 0}
                <!-- Reveal toggles opacity with NO transition: on macOS WebKit a
                     settled `transition-opacity` leaves the leave-change unpainted
                     until a reflow (the footer stuck visible until a resize). The
                     other hover-reveals here (message meta) already toggle opacity
                     instantly for the same reason. -->
                <div
                  class="pointer-events-none flex items-center gap-2 pt-0.5 opacity-0 group-focus-within/responses:pointer-events-auto group-focus-within/responses:opacity-100 group-hover/responses:pointer-events-auto group-hover/responses:opacity-100"
                  data-testid="fanout-actions-footer"
                >
                  <div class="border-border/60 h-px min-w-0 flex-1 border-t"></div>
                  <div class="flex shrink-0 items-center gap-1">
                    {#if fanoutCopyable.length > 0}
                      <Tooltip label="Copy all responses above" side="bottom">
                        {#snippet trigger(props)}
                          <span {...props} class="inline-flex shrink-0">
                            <CopyButton
                              text={fanoutCopyable}
                              label="Copy all responses above"
                              testid="fanout-copy"
                              class="shrink-0"
                            />
                          </span>
                        {/snippet}
                      </Tooltip>
                    {/if}
                    {#if fanoutEntries.length > 0}{@render fanoutToggleAll(fanoutEntries)}{/if}
                  </div>
                </div>
              {/if}
            </div>
          </div>
        {/if}
      </div>
    {/each}
    <!-- Held cross-agent forwards: submitted but still waiting on their source
         agents' turns to settle. Render at the bottom (newest pending action),
         in the recipient's pane(s) only, distinct from a "Queued…" send — a held
         forward issued no `send_message` yet, so it has no `pending_sends` entry;
         it lives in the project-keyed `heldForwards` store (survives navigation,
         lost on restart). -->
    {#each heldForwardsHere as entry (entry.held.forwardId)}
      {@render heldForwardRow(entry.held)}
    {/each}
  </div>
</div>

<ErrorDetailsDialog
  bind:open={detailsOpen}
  title={detailsTitle}
  message={detailsMessage}
  details={detailsText}
/>
