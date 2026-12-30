<script lang="ts">
  import {
    Check,
    ChartPie,
    ChevronDown,
    ChevronRight,
    Columns2,
    Eye,
    EyeOff,
    FileText,
    GitBranch,
    GripVertical,
    MoreHorizontal,
    Pencil,
    RotateCcw,
    SlidersHorizontal,
    Square,
    Terminal,
    Trash2,
    X,
  } from "@lucide/svelte";
  import { flip } from "svelte/animate";
  import type { AgentSelection, AgentRecord, AgentId, ProjectId } from "$lib/types";
  import {
    dispatchCompaction,
    dispatchContextReport,
    runtimes,
    stopAgent,
    transcripts,
  } from "$lib/state/index.svelte";
  import {
    supportsContextReport,
    supportsForkWithoutTurn,
    supportsManualCompaction,
  } from "$lib/harnessCapabilities";
  import {
    conversations,
    forkAgentWithoutSending,
    projects,
    historyRetryBlock,
    removeAgent,
    renameAgent,
    reorderAgents,
    retryAgentHistory,
    setAgentSelection,
  } from "$lib/state/workspace.svelte";
  import { DRAG_SLOP_PX, dropIndexForPointer, movedOrder } from "$lib/agentReorder";
  import ExpandCollapseIcon from "$lib/components/ui/ExpandCollapseIcon.svelte";
  import {
    SUPPORTS_COMPACTION_LIMIT,
    SUPPORTS_EFFORT_SELECTION,
    SUPPORTS_MODEL_SELECTION,
  } from "$lib/harnessDisplay";
  import {
    effortSupportFor,
    modelSwitchNote,
    selectionChanges,
    selectionIsValid,
  } from "$lib/agentSelection";
  import { preferences } from "$lib/preferences.svelte";
  import {
    AGENTS_SIDEBAR_DEFAULT_WIDTH,
    layout,
    sidebarMaxWidth,
    SIDEBAR_MIN_WIDTH,
  } from "$lib/layout.svelte";
  import DropdownMenu from "$lib/components/ui/DropdownMenu.svelte";
  import DropdownMenuItem from "$lib/components/ui/DropdownMenuItem.svelte";
  import AgentSelectionChip from "$lib/components/AgentSelectionChip.svelte";
  import AgentSelectionEditor from "$lib/components/AgentSelectionEditor.svelte";
  import Button from "$lib/components/ui/Button.svelte";
  import {
    agentSessionInfo,
    openSessionFile as apiOpenSessionFile,
    resumeAgentInTerminal,
    type AgentSessionInfo,
  } from "$lib/api";
  import { normalizeAgentName, validateAgentName, type NameValidation } from "$lib/agentName";
  import { cn, formatDuration, formatTokens, isIsoTimestampAfter } from "$lib/utils";
  import {
    contextOccupancy as occupancyFrom,
    contextReading,
    type CompactedReading,
    type ContextOccupancy,
    type ContextReading,
  } from "$lib/contextOccupancy";
  import {
    effectiveCompactionLimit,
    formatLimit,
    reachedCompactionLimit,
  } from "$lib/compactionLimit";
  import ResizeHandle from "$lib/components/ui/ResizeHandle.svelte";
  import SidebarPanel from "$lib/components/ui/SidebarPanel.svelte";
  import SidebarSection from "$lib/components/ui/SidebarSection.svelte";
  import {
    hiddenCount,
    isAgentHidden,
    layoutFor,
    moveAgentToNewPane,
    moveAgentToPane,
    paneOfAgent,
    showAllAgents,
    soloAgent,
    toggleAgentHidden,
  } from "$lib/state/transcriptPanes.svelte";
  import { selectAgent, selectionFor } from "$lib/state/recipientSelection.svelte";
  import {
    beginOperation,
    finishOperation,
    operationFor,
  } from "$lib/state/composeOperations.svelte";
  import { forkBlockFor } from "$lib/state/forkAvailability";
  import { agentIsCompactible, compactAllBlock } from "$lib/state/compactionAvailability";
  import { workflowRuns } from "$lib/state/workflows.svelte";
  import HarnessIcon from "$lib/components/ui/HarnessIcon.svelte";
  import ActivityRing from "$lib/components/ui/ActivityRing.svelte";
  import LoadingDots from "$lib/components/ui/LoadingDots.svelte";
  import { SUPPLEMENTAL_TOOLTIP_DELAY } from "$lib/components/ui/tooltip";
  import {
    activityPhrase,
    agentActivity,
    type AgentActivity,
    type WaitTarget,
  } from "$lib/state/agentActivity.svelte";
  import { now } from "$lib/state/clock.svelte";
  import PlusIcon from "$lib/components/ui/PlusIcon.svelte";
  import Tooltip from "$lib/components/ui/Tooltip.svelte";
  import TruncatedText from "$lib/components/ui/TruncatedText.svelte";
  import Dialog from "$lib/components/ui/Dialog.svelte";
  import ErrorDetailsDialog from "$lib/components/ui/ErrorDetailsDialog.svelte";
  import CopyButton from "$lib/components/ui/CopyButton.svelte";
  import Meter from "$lib/components/ui/Meter.svelte";
  import AgentEnvironment from "$lib/components/AgentEnvironment.svelte";
  import HarnessUsage from "$lib/components/HarnessUsage.svelte";
  import ContextBreakdown from "$lib/components/ContextBreakdown.svelte";
  import { ICON_BUTTON_CLASS, ICON_BUTTON_ON_PANEL_CLASS } from "$lib/components/ui/iconButton";

  /// An agent is "active" — currently driving work — when its turn is in-flight
  /// (run_status) or it still has queued sends. Gates the "Stop agent" action and
  /// the resume panel's stronger collision warning.
  function isActive(agentId: AgentId): boolean {
    const rt = runtimes[agentId];
    if (rt === undefined) return false;
    return (
      rt.run_status === "starting" ||
      rt.run_status === "processing" ||
      (rt.pending_sends ?? []).length > 0
    );
  }

  /// `onAddAgent` is the "+ Add agent" entry point in the sidebar header.
  /// Optional so existing callers + tests that don't pass it continue
  /// rendering; when absent, the button isn't shown.
  let {
    projectId,
    agents,
    onAddAgent,
  }: { projectId: ProjectId; agents: AgentRecord[]; onAddAgent?: () => void } = $props();
  const projectArchived = $derived(
    projects.list.find((project) => project.id === projectId)?.archived === true,
  );

  // Pane membership + visibility for this project's roster. The eye toggle and
  // the move-to-pane actions both key off the same optional-membership model.
  const rosterIds = $derived(agents.map((a) => a.id));
  const paneLayout = $derived(layoutFor(projectId, rosterIds));
  const hiddenAgentCount = $derived(hiddenCount(projectId, rosterIds));
  const recipientSelection = $derived(selectionFor(projectId));
  const workflowActive = $derived((workflowRuns[projectId]?.length ?? 0) > 0);

  /// Eye toggle: plain click hides/shows the agent within its pane; Alt-click
  /// solos it (show only this agent in its pane; Alt-click again restores) —
  /// the mixer/layer-tool gesture.
  function onVisibilityClick(agent: AgentRecord, event: MouseEvent): void {
    if (event.altKey) {
      soloAgent(projectId, rosterIds, agent.id);
    } else {
      toggleAgentHidden(projectId, rosterIds, agent.id);
    }
  }

  /// Live width during a resize drag; the store commits on pointer-up.
  let draftWidth = $state<number | null>(null);

  let sessionInfoByAgent = $state<Record<AgentId, AgentSessionInfo | null>>({});
  let sessionInfoStarted = $state<Record<AgentId, boolean>>({});
  let sessionInfoInFlight = $state<Record<AgentId, boolean>>({});
  let sessionInfoError = $state<{ agentId: AgentId; message: string } | null>(null);
  let resumeAgentId = $state<AgentId | null>(null);
  let resumeOpen = $state(false);
  let resumeLaunchSequence = 0;
  let resumeLaunchOperation = $state<{ id: number; agentId: AgentId } | null>(null);
  const resumeLaunching = $derived(resumeLaunchOperation !== null);
  let resumeLaunchError = $state<string | null>(null);
  /// Verbatim hydration-error dialog (per-agent "history failed to load"). The
  /// failure lives on `runtime.hydration_error`; this just tracks which agent's
  /// error is currently shown.
  let hydrationDetailsOpen = $state(false);
  let hydrationDetailsName = $state("");
  let hydrationDetailsError = $state("");
  let removeConfirmAgentId = $state<AgentId | null>(null);
  /// The agent whose context-bar compact button is armed — one click arms, a
  /// second runs it. Same two-step as delete, and for the same reason: the
  /// button sits inline with no menu around it, so a stray click would spend a
  /// turn's worth of tokens with nothing to undo it.
  let compactConfirmAgentId = $state<AgentId | null>(null);
  /// Holds the armed button's confirm tooltip open. One boolean, because only
  /// one agent is ever armed, and it is bound only by the armed branch.
  let compactConfirmTooltipOpen = $state(false);
  /// The header's "Compact all" button, armed the same way. Its own flag rather
  /// than a sentinel in `compactConfirmAgentId`: the two are never armed at
  /// once in practice (leaving one disarms it), and a sentinel would make every
  /// per-agent comparison carry a special case.
  let compactAllArmed = $state(false);
  let compactAllTooltipOpen = $state(false);
  let removingAgentId = $state<AgentId | null>(null);
  let removeError = $state<{ agentId: AgentId; message: string } | null>(null);
  /// A failed Fork from an agent's menu, shown on that agent's card. A fork
  /// still being created is read from the project's compose claim instead, so
  /// it survives this sidebar being closed and reopened.
  let forkError = $state<{ agentId: AgentId; message: string } | null>(null);
  let openSessionError = $state<{ agentId: AgentId; message: string } | null>(null);

  /// Selection writes send only the parts the user changed, measured against
  /// what they started from, so another client's change to a different setting
  /// survives. One agent-level busy flag still keeps two controls of the same
  /// card from saving at once.
  let selectionEditingAgentId = $state<AgentId | null>(null);
  let editSelection = $state<AgentSelection>({
    model: null,
    effort: null,
    model_choices: [],
    effort_choices: [],
    compaction_limit: null,
  });
  /// The selection the editor opened with: what a save is measured against.
  let editBaseline = $state.raw<AgentSelection>({
    model: null,
    effort: null,
    model_choices: [],
    effort_choices: [],
    compaction_limit: null,
  });
  let editBusy = $state<boolean>(false);
  let editError = $state<string | null>(null);
  let selectionSaving = $state<Record<AgentId, boolean>>({});
  let selectionSaveErrors = $state<Record<AgentId, string>>({});

  const editingAgent = $derived(
    selectionEditingAgentId === null
      ? null
      : (agents.find((a) => a.id === selectionEditingAgentId) ?? null),
  );
  const selectionPatch = $derived(selectionChanges(editBaseline, editSelection));
  const activePairChanged = $derived(
    selectionPatch.model !== undefined || selectionPatch.effort !== undefined,
  );
  const editingSize = $derived(editingAgent === null ? null : currentSize(editingAgent.id));
  const openingLimit = $derived(
    editingAgent === null
      ? null
      : effectiveCompactionLimit(
          editingAgent.harness,
          editBaseline.model,
          editBaseline.compaction_limit,
        ),
  );
  /// Picking the option the dialog opened on undoes the pick. The saved setting
  /// comes back, which can be one that only counts as Auto.
  function draftSelection(selection: AgentSelection): AgentSelection {
    return selection.model === editBaseline.model && selection.compaction_limit === openingLimit
      ? { ...selection, compaction_limit: editBaseline.compaction_limit }
      : selection;
  }
  /// Checked on every reply, because one can take the conversation past the
  /// drafted limit while the dialog is open. A limit the user did not change is
  /// never checked.
  const pickedLimitReached = $derived(
    editingAgent !== null &&
      selectionPatch.compaction_limit !== undefined &&
      reachedCompactionLimit(editingAgent.harness, editSelection, editingSize) !== null,
  );
  const editSwitchNote = $derived(
    editingAgent === null || selectionPatch.model === undefined
      ? null
      : modelSwitchNote(editingAgent.harness, editSelection, editingSize),
  );
  const canSaveSelection = $derived(
    editingAgent !== null &&
      (!activePairChanged || selectionIsValid(editSelection, editingAgent.harness)) &&
      !pickedLimitReached,
  );
  function canConfigureSelection(agent: AgentRecord): boolean {
    return SUPPORTS_MODEL_SELECTION[agent.harness] || SUPPORTS_EFFORT_SELECTION[agent.harness];
  }

  function selectionForAgent(agent: AgentRecord): AgentSelection {
    return {
      model: agent.model,
      effort: agent.effort,
      model_choices: agent.model_choices,
      effort_choices: agent.effort_choices,
      compaction_limit: agent.compaction_limit,
    };
  }

  function selectionBusy(agentId: AgentId): boolean {
    return selectionSaving[agentId] === true;
  }

  function openSelectionSettings(agent: AgentRecord): void {
    selectionEditingAgentId = agent.id;
    editBaseline = $state.snapshot(selectionForAgent(agent));
    editSelection = selectionForAgent(agent);
    editError = null;
    editBusy = false;
  }

  function closeChange(): void {
    selectionEditingAgentId = null;
    editError = null;
    editBusy = false;
  }

  async function submitChange(): Promise<void> {
    if (selectionEditingAgentId === null || editingAgent === null) return;
    const agentId = selectionEditingAgentId;
    if (!canSaveSelection) return;
    editBusy = true;
    selectionSaving[agentId] = true;
    editError = null;
    try {
      await setAgentSelection(agentId, $state.snapshot(selectionPatch));
      delete selectionSaveErrors[agentId];
      if (selectionEditingAgentId === agentId) closeChange();
    } catch (err) {
      if (selectionEditingAgentId === agentId) {
        editError = err instanceof Error ? err.message : String(err);
        editBusy = false;
      }
    } finally {
      delete selectionSaving[agentId];
    }
  }

  async function activateSelection(agent: AgentRecord, selection: AgentSelection): Promise<void> {
    if (selectionBusy(agent.id)) return;
    selectionSaving[agent.id] = true;
    delete selectionSaveErrors[agent.id];
    try {
      await setAgentSelection(agent.id, selectionChanges(selectionForAgent(agent), selection));
    } catch (err) {
      selectionSaveErrors[agent.id] = err instanceof Error ? err.message : String(err);
    } finally {
      delete selectionSaving[agent.id];
    }
  }

  const resumeAgent = $derived(
    resumeAgentId === null ? null : (agents.find((agent) => agent.id === resumeAgentId) ?? null),
  );
  /// The open dialog's command, or why there is none. `null` while it loads.
  /// Fetched for each opening instead of read from `sessionInfoByAgent`, which
  /// keeps the first command it got: the command carries the agent's compaction
  /// limit, so a kept one can name a limit the agent no longer has.
  let resumeCommand = $state<{ ok: true; text: string } | { ok: false; reason: string } | null>(
    null,
  );
  let resumeOpening = 0;

  function openResume(agentId: AgentId): void {
    const opening = ++resumeOpening;
    resumeAgentId = agentId;
    resumeLaunchError = null;
    resumeCommand = null;
    resumeOpen = true;
    const settle = (result: NonNullable<typeof resumeCommand>): void => {
      if (opening === resumeOpening) resumeCommand = result;
    };
    agentSessionInfo(agentId).then(
      ({ resume_command }) =>
        settle(
          resume_command === null
            ? { ok: false, reason: "This agent has no session to resume." }
            : { ok: true, text: resume_command },
        ),
      (err: unknown) =>
        settle({ ok: false, reason: err instanceof Error ? err.message : String(err) }),
    );
  }

  function closeResume(): void {
    resumeOpening += 1;
    resumeAgentId = null;
    resumeLaunchError = null;
  }

  async function launchResumeInTerminal(): Promise<void> {
    if (resumeAgent === null || resumeLaunching || isActive(resumeAgent.id)) return;
    const agentId = resumeAgent.id;
    const operationId = ++resumeLaunchSequence;
    resumeLaunchOperation = { id: operationId, agentId };
    resumeLaunchError = null;
    try {
      await resumeAgentInTerminal(agentId);
      if (resumeLaunchOperation?.id !== operationId) return;
      resumeLaunchOperation = null;
      if (resumeAgentId === agentId) {
        resumeOpen = false;
        closeResume();
      }
    } catch (err) {
      if (resumeLaunchOperation?.id !== operationId) return;
      resumeLaunchOperation = null;
      if (resumeAgentId === agentId) {
        resumeLaunchError = err instanceof Error ? err.message : String(err);
      }
    }
  }

  function hasSessionActions(info: AgentSessionInfo | null | undefined): boolean {
    return Boolean(info?.session_file || info?.resume_command);
  }

  function refreshAgentSessionInfo(agentId: AgentId, force = false): void {
    if (sessionInfoInFlight[agentId] === true) return;
    if (!force && sessionInfoStarted[agentId] === true) return;
    if (force && hasSessionActions(sessionInfoByAgent[agentId])) return;

    sessionInfoStarted[agentId] = true;
    sessionInfoInFlight[agentId] = true;
    void agentSessionInfo(agentId)
      .then((info) => {
        sessionInfoByAgent[agentId] = info;
        if (sessionInfoError?.agentId === agentId) sessionInfoError = null;
      })
      .catch((err: unknown) => {
        sessionInfoByAgent[agentId] = null;
        sessionInfoError = {
          agentId,
          message: err instanceof Error ? err.message : String(err),
        };
      })
      .finally(() => {
        sessionInfoInFlight[agentId] = false;
      });
  }

  $effect(() => {
    const ids = new Set(agents.map((agent) => agent.id));
    for (const agent of agents) {
      refreshAgentSessionInfo(agent.id);
    }

    for (const id of Object.keys(sessionInfoByAgent)) {
      if (!ids.has(id)) delete sessionInfoByAgent[id];
    }
    for (const id of Object.keys(sessionInfoStarted)) {
      if (!ids.has(id)) delete sessionInfoStarted[id];
    }
    for (const id of Object.keys(sessionInfoInFlight)) {
      if (!ids.has(id)) delete sessionInfoInFlight[id];
    }
    if (removeConfirmAgentId !== null && !ids.has(removeConfirmAgentId))
      removeConfirmAgentId = null;
    if (compactConfirmAgentId !== null && !ids.has(compactConfirmAgentId))
      compactConfirmAgentId = null;
    if (forkError !== null && !ids.has(forkError.agentId)) forkError = null;
    if (openSessionError !== null && !ids.has(openSessionError.agentId)) openSessionError = null;
    if (resumeAgentId !== null && !ids.has(resumeAgentId)) {
      closeResume();
      resumeOpen = false;
    }
    if (selectionEditingAgentId !== null && !ids.has(selectionEditingAgentId)) closeChange();
    for (const id of Object.keys(selectionSaving)) {
      if (!ids.has(id)) delete selectionSaving[id];
    }
    for (const id of Object.keys(selectionSaveErrors)) {
      if (!ids.has(id)) delete selectionSaveErrors[id];
    }
    if (reorderError !== null && !ids.has(reorderError.agentId)) reorderError = null;
    if (dragState !== null && !ids.has(dragState.agentId)) dragState = null;
    if (hoveredAgentId !== null && !ids.has(hoveredAgentId)) hoveredAgentId = null;
  });

  async function openSessionFile(agent: AgentRecord): Promise<void> {
    const info = sessionInfoByAgent[agent.id];
    if (!info?.session_file) return;
    openSessionError = null;
    try {
      // The same cached answer that chose the label, so a click on "Open copy"
      // always asks for a copy even if the file has changed since.
      await apiOpenSessionFile(agent.id, info.session_file_compressed === true);
    } catch (err) {
      openSessionError = {
        agentId: agent.id,
        message: err instanceof Error ? err.message : String(err),
      };
    }
  }

  function startRemove(agent: AgentRecord): void {
    removeError = null;
    removeConfirmAgentId = agent.id;
  }

  function cancelRemove(agentId: AgentId): void {
    if (removeConfirmAgentId === agentId) removeConfirmAgentId = null;
  }

  function cardClickToggles(event: MouseEvent): boolean {
    if (!(event.target instanceof Element)) return false;
    if (event.target.closest('[data-testid="agent-name"]') !== null) return false;
    const interactive = event.target.closest(
      "button, a, input, textarea, select, [role], [tabindex], [data-agent-card-control]",
    );
    if (interactive !== null && interactive !== event.currentTarget) return false;
    const selection = window.getSelection();
    return selection === null || selection.isCollapsed;
  }

  function onAgentCardClick(agentId: AgentId, event: MouseEvent): void {
    if (cardClickToggles(event)) toggleCollapsed(agentId);
  }

  function onAgentCardDoubleClick(agent: AgentRecord, event: MouseEvent): void {
    if (!(event.target instanceof Element)) return;
    if (event.target.closest('[data-testid="agent-name"]') === null) return;
    event.preventDefault();
    startEdit(agent);
  }

  function onAgentCardKeydown(agentId: AgentId, event: KeyboardEvent): void {
    if (event.target !== event.currentTarget || (event.key !== "Enter" && event.key !== " "))
      return;
    event.preventDefault();
    toggleCollapsed(agentId);
  }

  function agentRowPointerActions(node: HTMLElement, agentId: AgentId): { destroy: () => void } {
    const handlePointerEnter = (): void => {
      hoveredAgentId = agentId;
      refreshAgentSessionInfo(agentId, true);
    };
    const handlePointerLeave = (): void => {
      if (hoveredAgentId === agentId) hoveredAgentId = null;
      cancelRemove(agentId);
    };
    const handleClick = (event: MouseEvent): void => onAgentCardClick(agentId, event);
    const handleDoubleClick = (event: MouseEvent): void => {
      const agent = agents.find((candidate) => candidate.id === agentId);
      if (agent !== undefined) onAgentCardDoubleClick(agent, event);
    };
    // Alt+Arrow reorders the focused card. Skipped while typing — Alt+Arrow is
    // a text-caret motion inside the rename input.
    const handleKeydown = (event: KeyboardEvent): void => {
      onAgentCardKeydown(agentId, event);
      if (event.defaultPrevented) return;
      if (!event.altKey || (event.key !== "ArrowUp" && event.key !== "ArrowDown")) return;
      if (event.target instanceof HTMLInputElement || event.target instanceof HTMLTextAreaElement)
        return;
      event.preventDefault();
      event.stopPropagation();
      void moveAgentBy(agentId, event.key === "ArrowUp" ? -1 : 1);
    };
    node.addEventListener("pointerenter", handlePointerEnter);
    node.addEventListener("pointerleave", handlePointerLeave);
    node.addEventListener("click", handleClick);
    node.addEventListener("dblclick", handleDoubleClick);
    node.addEventListener("keydown", handleKeydown);
    return {
      destroy: () => {
        node.removeEventListener("pointerenter", handlePointerEnter);
        node.removeEventListener("pointerleave", handlePointerLeave);
        node.removeEventListener("click", handleClick);
        node.removeEventListener("dblclick", handleDoubleClick);
        node.removeEventListener("keydown", handleKeydown);
      },
    };
  }

  // --- Hover-revealed card controls ---------------------------------------
  // These give their width back when hidden rather than standing as an
  // invisible gutter. Measured in WebKit at the 280px default: the gutter held
  // 59px of empty space beside a name clipped by 39px, so reserving it cost
  // more room than the name was short — and the card's most-read text lost to
  // controls that were not on screen. Reclaiming it fits names that previously
  // could not fit at any sidebar width.
  //
  // Width and margin transition, so revealing the cluster slides the harness
  // icon rather than snapping it; that motion is what the reserved gutter was
  // trading the name's width to avoid. Same treatment the pane-member chips
  // use for their remove control.
  //
  // The reveal conditions have to be spelled out per variant: Tailwind scans
  // for literal class strings, so a composed `${variant}:w-[26px]` would never
  // be generated.
  const CONTROL_COLLAPSED =
    "pointer-events-none w-0 overflow-hidden opacity-0 transition-[width,margin,opacity]";
  const CONTROL_REVEAL_ICON_BUTTON = [
    "group-hover:pointer-events-auto group-hover:ml-0.5 group-hover:w-[26px] group-hover:opacity-100",
    "group-focus-visible:pointer-events-auto group-focus-visible:ml-0.5 group-focus-visible:w-[26px] group-focus-visible:opacity-100",
    "group-has-[:focus-visible]:pointer-events-auto group-has-[:focus-visible]:ml-0.5 group-has-[:focus-visible]:w-[26px] group-has-[:focus-visible]:opacity-100",
    "group-has-[[data-state=open]]:pointer-events-auto group-has-[[data-state=open]]:ml-0.5 group-has-[[data-state=open]]:w-[26px] group-has-[[data-state=open]]:opacity-100",
  ].join(" ");
  const CONTROL_REVEAL_GRIP = [
    "group-hover:pointer-events-auto group-hover:ml-0.5 group-hover:w-3 group-hover:opacity-100",
    "group-focus-visible:pointer-events-auto group-focus-visible:ml-0.5 group-focus-visible:w-3 group-focus-visible:opacity-100",
    "group-has-[:focus-visible]:pointer-events-auto group-has-[:focus-visible]:ml-0.5 group-has-[:focus-visible]:w-3 group-has-[:focus-visible]:opacity-100",
    "group-has-[[data-state=open]]:pointer-events-auto group-has-[[data-state=open]]:ml-0.5 group-has-[[data-state=open]]:w-3 group-has-[[data-state=open]]:opacity-100",
  ].join(" ");

  // --- Roster reordering -------------------------------------------------
  // Roster order is the canonical display order app-wide (these cards, the
  // compose chips and their ⌘1..9 numbering, pane columns), so all reorder
  // gestures funnel into one commit path: Alt+Arrow and dragging the leading-edge
  // hover grip.

  let reorderError = $state<{ agentId: AgentId; message: string } | null>(null);

  /// In-flight grip drag. `order` is the local preview the cards render from
  /// while dragging; the store is only touched on drop. `started` gates the
  /// slop threshold — an un-started drag is just a pressed grip and has no
  /// effect.
  let dragState = $state<{
    agentId: AgentId;
    pointerId: number;
    started: boolean;
    startX: number;
    startY: number;
    order: AgentId[];
  } | null>(null);

  /// Card currently under the pointer — the target of the Alt+Arrow reorder
  /// chord. Hover, not focus, because macOS WebKit does not focus buttons on
  /// click, so a focus-scoped chord would be unreachable by mouse. Mirrors
  /// `hoveredPaneId` in TranscriptPanes.
  let hoveredAgentId = $state<AgentId | null>(null);

  let agentListEl: HTMLElement | null = null;

  const displayAgents = $derived.by(() => {
    if (dragState === null || !dragState.started) return agents;
    const byId = new Map(agents.map((a) => [a.id, a]));
    const preview = dragState.order.flatMap((id) => byId.get(id) ?? []);
    return preview.length === agents.length ? preview : agents;
  });

  async function commitOrder(agentId: AgentId, order: AgentId[]): Promise<void> {
    if (order.length !== rosterIds.length || order.every((id, i) => id === rosterIds[i])) return;
    reorderError = null;
    try {
      await reorderAgents(projectId, order);
    } catch (err) {
      reorderError = {
        agentId,
        message: err instanceof Error ? err.message : String(err),
      };
    }
  }

  async function moveAgentBy(agentId: AgentId, delta: -1 | 1): Promise<void> {
    const from = rosterIds.indexOf(agentId);
    await commitOrder(agentId, movedOrder(rosterIds, from, from + delta));
  }

  /// Recompute the preview order from the rendered cards' midpoints. Reads
  /// geometry from the DOM (display order) rather than tracking it, so the
  /// math stays correct under collapsed/expanded cards of different heights.
  function updateDragOrder(drag: NonNullable<typeof dragState>, pointerY: number): void {
    if (agentListEl === null) return;
    const others: AgentId[] = [];
    const midpoints: number[] = [];
    for (const card of agentListEl.querySelectorAll<HTMLElement>("[data-agent-id]")) {
      const id = card.dataset.agentId;
      if (id === undefined || id === drag.agentId) continue;
      const rect = card.getBoundingClientRect();
      others.push(id);
      midpoints.push(rect.top + rect.height / 2);
    }
    const at = dropIndexForPointer(midpoints, pointerY);
    const next = [...others.slice(0, at), drag.agentId, ...others.slice(at)];
    if (!next.every((id, i) => id === drag.order[i])) drag.order = next;
  }

  /// Nudge the nearest scrollable ancestor while the drag pointer hugs its
  /// edge. Advances per pointermove (no rAF loop) — continuing to scroll
  /// requires wiggling the pointer, an accepted simplification for a sidebar
  /// roster.
  function dragAutoScroll(pointerY: number): void {
    for (let el = agentListEl; el !== null; el = el.parentElement) {
      if (el.scrollHeight <= el.clientHeight + 1) continue;
      const overflowY = getComputedStyle(el).overflowY;
      if (overflowY !== "auto" && overflowY !== "scroll") continue;
      const rect = el.getBoundingClientRect();
      if (pointerY < rect.top + 28) el.scrollTop -= 10;
      else if (pointerY > rect.bottom - 28) el.scrollTop += 10;
      return;
    }
  }

  /// Swallow the click the browser synthesizes right after pointerup, so
  /// dropping (or Escape-releasing) a drag never also toggles a card's
  /// collapse. Capture-phase, self-removing: the click fires synchronously
  /// after pointerup, so if none arrives by the next macrotask there is
  /// nothing to swallow and the trap is disarmed.
  function swallowNextClick(): void {
    const swallow = (event: MouseEvent): void => {
      event.preventDefault();
      event.stopPropagation();
    };
    window.addEventListener("click", swallow, { capture: true });
    setTimeout(() => window.removeEventListener("click", swallow, { capture: true }), 0);
  }

  /// Drag session: pointerdown on the grip arms it; move/up/cancel/Escape are
  /// window-level for the drag's lifetime. Window, NOT element listeners with
  /// pointer capture: the keyed {#each} moves the dragged card's DOM node on
  /// every preview reorder, and re-inserting a node silently releases its
  /// pointer capture — the drag would freeze mid-gesture (same pattern as the
  /// pane-gutter resize in TranscriptPanes).
  function beginDrag(agentId: AgentId, event: PointerEvent): void {
    if (agents.length < 2 || event.button !== 0 || dragState !== null) return;
    // Suppress text selection / focus side effects; the grip's click (collapse
    // toggle) still fires if the press never passes the slop threshold.
    event.preventDefault();
    const pointerId = event.pointerId;
    let cancelled = false;
    dragState = {
      agentId,
      pointerId,
      started: false,
      startX: event.clientX,
      startY: event.clientY,
      order: agents.map((a) => a.id),
    };
    const onMove = (e: PointerEvent): void => {
      if (e.pointerId !== pointerId || cancelled) return;
      const drag = dragState;
      if (drag === null) return;
      if (!drag.started) {
        if (Math.hypot(e.clientX - drag.startX, e.clientY - drag.startY) < DRAG_SLOP_PX) return;
        drag.started = true;
      }
      dragAutoScroll(e.clientY);
      updateDragOrder(drag, e.clientY);
    };
    const onUp = (e: PointerEvent): void => {
      if (e.pointerId !== pointerId) return;
      const drag = dragState;
      const started = cancelled || drag?.started === true;
      cleanup();
      dragState = null;
      if (started) swallowNextClick();
      if (cancelled || drag === null || !drag.started) return;
      void commitOrder(drag.agentId, drag.order);
    };
    const onCancel = (e: PointerEvent): void => {
      if (e.pointerId !== pointerId) return;
      cleanup();
      dragState = null;
    };
    // Escape reverts the preview immediately but keeps the listeners armed
    // until the actual pointerup, whose synthesized click still needs
    // swallowing.
    const onKey = (e: KeyboardEvent): void => {
      if (e.key !== "Escape" || cancelled || dragState?.started !== true) return;
      e.preventDefault();
      cancelled = true;
      dragState = null;
    };
    const cleanup = (): void => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
      window.removeEventListener("keydown", onKey, { capture: true });
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
    window.addEventListener("keydown", onKey, { capture: true });
  }

  function gripDrag(node: HTMLElement, agentId: AgentId): { destroy: () => void } {
    const onPointerDown = (event: PointerEvent): void => beginDrag(agentId, event);
    node.addEventListener("pointerdown", onPointerDown);
    return {
      destroy: () => node.removeEventListener("pointerdown", onPointerDown),
    };
  }

  /// Alt+Arrow reorders the card under the pointer. The per-card focus-within
  /// handler (see `agentRowPointerActions`) takes precedence via
  /// stopPropagation when keyboard focus is inside a card.
  function onWindowKeydown(event: KeyboardEvent): void {
    if (!event.altKey || (event.key !== "ArrowUp" && event.key !== "ArrowDown")) return;
    if (hoveredAgentId === null) return;
    if (event.target instanceof HTMLInputElement || event.target instanceof HTMLTextAreaElement)
      return;
    event.preventDefault();
    void moveAgentBy(hoveredAgentId, event.key === "ArrowUp" ? -1 : 1);
  }

  async function confirmRemove(agent: AgentRecord): Promise<void> {
    removingAgentId = agent.id;
    removeError = null;
    try {
      await removeAgent(agent.id);
      layout.removeAgentCardState(projectId, agent.id);
      if (removeConfirmAgentId === agent.id) removeConfirmAgentId = null;
    } catch (err) {
      removeConfirmAgentId = null;
      removeError = {
        agentId: agent.id,
        message: err instanceof Error ? err.message : String(err),
      };
    } finally {
      removingAgentId = null;
    }
  }

  /// Start a manual compaction for `agentId`. The `send_id` is minted here, the
  /// same way the compose bar mints one per send, so the queued row has
  /// something to cancel with before any `turn_start` carries the id back.
  /// A tooltip trigger's own handler for `name`, so a trigger that needs its
  /// own handler can run both. Spreading the trigger props and then declaring
  /// the same handler on the element silently REPLACES the tooltip's — for
  /// `onpointerleave` that means it never closes, and hovering the next
  /// trigger stacks a second one behind it.
  function triggerHandler(
    props: Record<string, unknown>,
    name: string,
  ): ((event: Event) => void) | undefined {
    const handler = props[name];
    return typeof handler === "function" ? (handler as (event: Event) => void) : undefined;
  }

  function disarmCompaction(): void {
    compactConfirmAgentId = null;
    compactConfirmTooltipOpen = false;
  }

  async function startCompaction(agentId: AgentId): Promise<void> {
    disarmCompaction();
    if (projectArchived) return;
    await dispatchCompaction(agentId, crypto.randomUUID());
  }

  function disarmCompactAll(): void {
    compactAllArmed = false;
    compactAllTooltipOpen = false;
  }

  function agentCount(count: number): string {
    return count === 1 ? "1 agent" : `${count} agents`;
  }

  /// Compact every agent that can be compacted, each as its own queued turn with
  /// its own send id: a compaction is never a fan-out, so nothing groups them.
  /// The eligible set is snapshotted first, because each dispatch registers a
  /// pending compaction, which would remove that agent from the set mid-loop.
  async function startCompactAll(): Promise<void> {
    if (projectArchived) return;
    const ids = compactibleAgentIds;
    disarmCompactAll();
    await Promise.all(ids.map((id) => dispatchCompaction(id, crypto.randomUUID())));
  }

  const COMPOSE_CLAIM_HELD = "Another send in this project is still in progress.";

  /// Why the menu's Fork item is unavailable for `agent`, or `null`. The
  /// project and agent conditions are the compose box's (`forkBlockFor`). The
  /// rest are this item's own:
  ///
  /// - **A running workflow.** Creating the fork locks the original's session
  ///   for about a second, and a step sent to it then is refused and fails the
  ///   run. The compose box's Fork can't hit this: a run's progress view
  ///   replaces the compose box. A finished or failed run left on screen
  ///   doesn't block.
  /// - **The compose claim.** A send waiting on a browser sign-in holds it with
  ///   no time limit, and without a reason the click would do nothing.
  function menuForkBlock(agent: AgentRecord): string | null {
    if (projectArchived) return "Unarchive this project before forking an agent.";
    const shared = forkBlockFor(projectId, agent);
    if (shared !== null) return shared;
    if ((workflowRuns[projectId] ?? []).some((run) => run.status === "running")) {
      return "Fork is available once the workflow running in this project has finished.";
    }
    const operation = operationFor(projectId);
    if (operation === undefined) return null;
    return operation.kind === "menu_fork"
      ? "A fork is already being created in this project."
      : COMPOSE_CLAIM_HELD;
  }

  function forkInFlightFrom(agentId: AgentId): boolean {
    const operation = operationFor(projectId);
    return operation?.kind === "menu_fork" && operation.sourceId === agentId;
  }

  /// Fork `agent` into its own pane and send nothing. Codex only: a Codex fork
  /// exists as soon as it is created, while a Claude fork can only come into
  /// existence as a turn, so Claude's Fork is the compose box's.
  ///
  /// Holds the project's compose claim while the fork is created, as the
  /// compose box's fork does. The original's session is locked for that second,
  /// so a compose send to it would be refused with "resend"; with the claim
  /// held, the compose bar is disabled for the second instead. The claim ends
  /// once the fork exists: its earlier conversation then loads with only the
  /// fork waiting, and a failed load shows the history-load error with Retry on
  /// the fork's own card.
  async function forkFromMenu(agent: AgentRecord): Promise<void> {
    // This sidebar is reused across projects, so release the claim in the
    // project it was taken in, whichever one is showing by then.
    const forkProjectId = projectId;
    forkError = null;
    const opId = beginOperation(forkProjectId, { kind: "menu_fork", sourceId: agent.id });
    if (opId === null) {
      // The item is disabled while a claim is held; this covers one taken
      // between the menu rendering and the click.
      forkError = { agentId: agent.id, message: COMPOSE_CLAIM_HELD };
      return;
    }
    try {
      await forkAgentWithoutSending(agent.id);
    } catch (err) {
      forkError = { agentId: agent.id, message: err instanceof Error ? err.message : String(err) };
    } finally {
      finishOperation(forkProjectId, opId);
    }
  }

  /// The agent whose breakdown panel is open, or `null`. One at a time — the
  /// panel is a modal.
  let breakdownAgentId = $state<AgentId | null>(null);
  const breakdownAgent = $derived(
    breakdownAgentId === null ? undefined : agents.find((a) => a.id === breakdownAgentId),
  );

  /// Whether this agent's own context report is the thing occupying it. The
  /// entry points below gate on the agent being idle, which would otherwise
  /// lock the user out of the panel their own report is filling: the dispatch
  /// makes the agent busy, so closing the dialog mid-run would leave no way
  /// back to the spinner.
  function contextReportInFlight(agentId: AgentId): boolean {
    const phase = runtimes[agentId]?.context_report_request?.phase;
    return phase === "queued" || phase === "running";
  }

  /// A breakdown can only be asked for while the agent is idle. The report
  /// goes through the same per-agent FIFO as sends, so on a busy agent it
  /// waits out the in-flight turn *and* every queued send — leaving the panel
  /// a featureless spinner for minutes, since opening is what dispatches.
  /// Refusing at the entry point keeps the wait to the ~1s an idle report
  /// takes, which is the wait the spinner-only panel was designed around.
  ///
  /// An agent with no runtime yet reads as idle, not busy: `run_status` is the
  /// dispatch lifecycle, so its absence means nothing has ever been dispatched.
  /// Defaulting the other way would disable the breakdown on exactly the agents
  /// most likely to be asked about — the ones just restored on project open.
  function canOpenContextBreakdown(agentId: AgentId): boolean {
    if (projectArchived)
      return runtimes[agentId]?.last_context_report != null || contextReportInFlight(agentId);
    return (runtimes[agentId]?.run_status ?? "idle") === "idle" || contextReportInFlight(agentId);
  }

  /// Open first so feedback is immediate, then dispatch. **Opening is the
  /// refresh** — the panel carries no button, so every entry point asks for a
  /// current breakdown, and re-opening is how the user asks for another one
  /// (including after a failure). Cheap enough to do unconditionally: the
  /// report runs locally and bills nothing.
  ///
  /// The one exception is a request already queued or running, which would
  /// orphan the first request's correlation — that slot is single-occupancy, so
  /// closing and reopening mid-run rides the run already in flight.
  function openContextBreakdown(agentId: AgentId): void {
    breakdownAgentId = agentId;
    if (projectArchived || contextReportInFlight(agentId)) return;
    void startContextReport(agentId);
  }

  /// Unlike the compact button, no arm-then-confirm step: a report costs
  /// nothing, changes nothing, and is the thing the user just asked for.
  async function startContextReport(agentId: AgentId): Promise<void> {
    await dispatchContextReport(agentId, crypto.randomUUID());
  }

  /// Each agent's newest compaction marker that recorded the compacted
  /// context's size. Markers live in the project's merged conversation, not in
  /// the agent's turn list, and that conversation changes only when history
  /// loads or reloads. Derived once per such change rather than rescanned in
  /// `contextOccupancy`, which reruns on every streamed update.
  const latestCompactedContexts = $derived.by(() => {
    // Rebuilt whole on each change, never mutated afterwards.
    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const newest = new Map<AgentId, CompactedReading>();
    for (const item of conversations[projectId]?.items ?? []) {
      if (item.kind !== "system_marker") continue;
      if (item.marker.marker_kind !== "compaction" || item.marker.context_after === null) continue;
      const current = newest.get(item.agent_id);
      if (current === undefined || isIsoTimestampAfter(item.at, current.at)) {
        newest.set(item.agent_id, { at: item.at, ...item.marker.context_after });
      }
    }
    return newest;
  });

  /// When each agent's newest compaction marker sits, sized or not: "Compact
  /// all" skips an agent whose latest action is a compaction, and after a reopen
  /// the marker is the compaction's only trace. Separate from the sized map
  /// above so a Codex marker from a file that recorded no size still counts.
  const latestCompactionMarkerTimes = $derived.by(() => {
    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const newest = new Map<AgentId, string>();
    for (const item of conversations[projectId]?.items ?? []) {
      if (item.kind !== "system_marker" || item.marker.marker_kind !== "compaction") continue;
      const current = newest.get(item.agent_id);
      if (current === undefined || isIsoTimestampAfter(item.at, current)) {
        newest.set(item.agent_id, item.at);
      }
    }
    return newest;
  });

  /// Why the header's "Compact all" is unavailable for the whole project (its
  /// folder is gone, or its history hasn't loaded), or `null`.
  const compactAllBlockReason = $derived(
    projectArchived
      ? "Unarchive this project before compacting its agents."
      : compactAllBlock(projectId),
  );

  /// The agents "Compact all" would compact, in roster order. None while the
  /// button is blocked, so no count and no armed state can show.
  const compactibleAgentIds = $derived(
    compactAllBlockReason !== null
      ? []
      : agents
          .filter((agent) => agentIsCompactible(agent, latestCompactionMarkerTimes.get(agent.id)))
          .map((agent) => agent.id),
  );

  // An armed "Compact all" whose eligible set empties (the project went back to
  // loading on a retry, or the last eligible agent's compaction was queued from
  // its own button) disarms, so a later refill can't turn one click into a
  // dispatch. Hiding the confirm while the set is empty is not enough: the
  // flag would survive and the confirm would reappear with it.
  $effect(() => {
    if (compactAllArmed && compactibleAgentIds.length === 0) disarmCompactAll();
  });

  function readingFor(agentId: AgentId): ContextReading | undefined {
    return contextReading(transcripts[agentId] ?? [], latestCompactedContexts.get(agentId));
  }

  /// The tokens in an agent's conversation, known even when its harness reported
  /// no window and the card shows no bar.
  function currentSize(agentId: AgentId): number | null {
    return readingFor(agentId)?.usedTokens ?? null;
  }

  /// The context bar's figures for one agent, or `undefined` when the card shows
  /// no bar: the rule lives in `$lib/contextOccupancy`, shared with agent
  /// access's copy, which also reports a conversation larger than its limit.
  function contextOccupancy(agent: AgentRecord): ContextOccupancy | undefined {
    const occupancy = occupancyFrom(readingFor(agent.id), agent);
    return occupancy !== undefined && occupancy.compactionLimitFraction <= 1
      ? occupancy
      : undefined;
  }

  function contextTooltip(context: ContextOccupancy): string {
    const limit = formatLimit(context.compactionLimitTokens);
    // "an" before a number spoken from "eight", "eleven" or "eighteen".
    const article = /^(?:8|1[18](?!\d))/.test(limit) ? "an" : "a";
    const kind = context.limitIsWindow ? "context window" : "compaction limit";
    return `${formatTokens(context.usedTokens)} tokens in the conversation, of ${article} ${limit} ${kind}`;
  }

  function toggleCollapsed(agentId: AgentId): void {
    layout.setAgentCardCollapsed(
      projectId,
      agentId,
      !layout.agentCardCollapsedFor(projectId, agentId),
    );
  }

  const allExpanded = $derived(
    agents.every((agent) => !layout.agentCardCollapsedFor(projectId, agent.id)),
  );

  function toggleAll(): void {
    layout.setAllAgentCardsCollapsed(
      projectId,
      agents.map((agent) => agent.id),
      allExpanded,
    );
  }

  /// Inline rename editor. Only one card edits at a time, so a single
  /// `editingAgentId` + `draftName` suffices; `renameError` holds a backend
  /// rejection (the live format/uniqueness check is `renameValidation`, the
  /// frontend mirror of the backend rules — the backend stays authoritative).
  let editingAgentId = $state<AgentId | null>(null);
  let draftName = $state<string>("");
  let renaming = $state<boolean>(false);
  let renameError = $state<string | null>(null);

  /// Validate the draft against the live roster, excluding the agent being
  /// edited so re-saving its own (or a case/hyphen-variant) name isn't a false
  /// duplicate. `renameMessage` suppresses the `empty` reason so an emptied
  /// field disables save without nagging mid-edit (mirrors the create form).
  const renameValidation = $derived<NameValidation>(
    editingAgentId === null ? { ok: true } : validateAgentName(draftName, agents, editingAgentId),
  );
  const renameMessage = $derived(
    renameValidation.ok || renameValidation.reason === "empty" ? null : renameValidation.message,
  );
  const canSave = $derived(renameValidation.ok && !renaming);

  function startEdit(agent: AgentRecord): void {
    editingAgentId = agent.id;
    draftName = agent.name;
    renameError = null;
  }

  function cancelEdit(): void {
    editingAgentId = null;
    renameError = null;
  }

  /// Commit the draft. An unchanged verbatim name skips the round-trip (a no-op
  /// rename just exits edit mode). On success the roster updates and we leave
  /// edit mode; on a backend rejection we stay in edit mode and surface it.
  async function commitEdit(agent: AgentRecord): Promise<void> {
    // Same gate the save button uses (`!canSave`), so the Enter path can't
    // double-submit while a rename is already in flight. Preserves the
    // unchanged-name skip: validation ok + not renaming → proceeds → the
    // `next === agent.name` branch exits without a round-trip.
    if (!canSave) return;
    const next = normalizeAgentName(draftName);
    if (next === agent.name) {
      cancelEdit();
      return;
    }
    renaming = true;
    renameError = null;
    try {
      await renameAgent(agent.id, next);
      editingAgentId = null;
    } catch (err) {
      renameError = err instanceof Error ? err.message : String(err);
    } finally {
      renaming = false;
    }
  }

  function onRenameKeydown(event: KeyboardEvent, agent: AgentRecord): void {
    if (event.key === "Enter") {
      event.preventDefault();
      void commitEdit(agent);
    } else if (event.key === "Escape") {
      event.preventDefault();
      cancelEdit();
    }
  }

  /// Focus + select the edit field once it mounts. Deferred a frame so the
  /// input is mounted and ready before selection.
  function focusSelect(node: HTMLInputElement): void {
    requestAnimationFrame(() => {
      node.focus();
      node.select();
    });
  }
</script>

<!-- One description for one action, rendered by both affordances that trigger
     it: the agent-menu item and the context-bar button. Second line muted — a
     mechanical footnote to the first, not a second instruction. The armed
     button says only "Confirm compaction?"; at that point the user has already
     read this and is being asked one question. -->

{#snippet compactTooltipContent()}
  <div class="max-w-xs space-y-1 text-[13px]">
    <p class="font-medium">Compact the conversation</p>
    <p class="text-primary-fg/70">Runs as a turn; queues if the agent is busy.</p>
  </div>
{/snippet}

<!-- The card's status row while the agent is not idle. Its detail (every
     agent waited on, a failure's reason) rides a hover tooltip rather than a
     Tab stop; the same words sit in visually hidden text, and the card's own
     label names the state. No live region: nothing here is announced as it
     changes. -->
{#snippet statusLine(activity: Exclude<AgentActivity, { kind: "idle" }>)}
  {#if activity.kind === "working"}
    <div
      class="mt-1.5 flex min-w-0 items-center gap-1.5 text-xs"
      data-testid="agent-status"
      data-status="working"
    >
      <span class="text-status-processing font-medium">Working</span>
      <LoadingDots class="text-status-processing" />
      {#if activity.startedAt !== undefined}
        <span class="text-muted tabular-nums" data-testid="agent-status-elapsed">
          {formatDuration(now() - Date.parse(activity.startedAt))}
        </span>
      {/if}
    </div>
  {:else if activity.kind === "waiting"}
    <!-- Names every target in full: the line counts all but the first, and
         truncates a long first name at narrow widths. -->
    <Tooltip
      label={`Waiting for ${activity.on.map((target) => target.name).join(", ")}`}
      delayDuration={SUPPLEMENTAL_TOOLTIP_DELAY}
      focusable={false}
    >
      {#snippet trigger(props)}
        {@render waitingLine(activity.on, props)}
      {/snippet}
    </Tooltip>
  {:else}
    <Tooltip delayDuration={SUPPLEMENTAL_TOOLTIP_DELAY} focusable={false}>
      {#snippet trigger(props)}
        <div
          {...props}
          class="mt-1.5 flex min-w-0 items-center text-xs"
          data-testid="agent-status"
          data-status="failed"
        >
          <span class="text-status-failed truncate font-medium">Last turn failed</span>
          <span class="sr-only">: {activity.reason}</span>
        </div>
      {/snippet}
      <p
        class="max-w-xs text-[13px] break-words whitespace-pre-line"
        data-testid="agent-status-failure-reason"
      >
        {activity.reason}
      </p>
    </Tooltip>
  {/if}
{/snippet}

<!-- One target is named; the rest are counted, and listed by the tooltip. -->
{#snippet waitingLine(on: WaitTarget[], props: Record<string, unknown>)}
  {@const first = on[0]}
  <div
    {...props}
    class="text-muted mt-1.5 flex min-w-0 items-center gap-1 text-xs"
    data-testid="agent-status"
    data-status="waiting"
  >
    <span class="shrink-0">Waiting for</span>
    {#if first !== undefined}{@render waitTarget(first)}{/if}
    {#if on.length > 1}
      <span class="shrink-0" data-testid="agent-status-wait-more">+{on.length - 1}</span>
      <span class="sr-only"
        >{on
          .slice(1)
          .map((target) => target.name)
          .join(", ")}</span
      >
    {/if}
  </div>
{/snippet}

<!-- The pane headers' member chip, at the 16px the card's line allows. -->
{#snippet waitTarget(target: WaitTarget)}
  {#if target.kind === "agent"}
    <span
      class="border-border bg-panel text-fg inline-flex h-4 min-w-0 items-center rounded-full border px-1.5 text-[11px]"
      data-testid="agent-status-wait-chip"
    >
      {#if target.harness !== undefined}
        <HarnessIcon harness={target.harness} size="sm" class="mr-1 h-3 w-3 shrink-0" />
      {/if}
      <span class="truncate">{target.name}</span>
    </span>
  {:else}
    <span class="text-fg min-w-0 truncate">{target.name}</span>
  {/if}
{/snippet}

<svelte:window onkeydown={onWindowKeydown} />

<SidebarPanel side="right" width={draftWidth ?? layout.agentsSidebarWidth} testid="sidebar">
  <ResizeHandle
    value={() => draftWidth ?? layout.agentsSidebarWidth}
    min={SIDEBAR_MIN_WIDTH}
    max={sidebarMaxWidth}
    edge="start"
    label="Resize agents sidebar"
    testid="agents-sidebar-resizer"
    class="hover:bg-focus absolute inset-y-0 left-0 z-10 w-1 transition-colors"
    onDraft={(px) => (draftWidth = px)}
    onCommit={(px) => {
      layout.agentsSidebarWidth = px;
      draftWidth = null;
    }}
    onReset={() => {
      layout.agentsSidebarWidth = AGENTS_SIDEBAR_DEFAULT_WIDTH;
      draftWidth = null;
    }}
  />
  <SidebarSection title="Agents">
    {#snippet action()}
      <div class="flex items-center gap-0.5">
        {#if hiddenAgentCount > 0}
          <Tooltip label="Show all agents" side="bottom">
            {#snippet trigger(props)}
              <button
                {...props}
                type="button"
                class="text-muted hover:text-fg shrink-0 px-1 text-[11px] hover:underline"
                aria-label={`${hiddenAgentCount} hidden — show all agents`}
                data-testid="sidebar-show-all-agents"
                onclick={() => showAllAgents(projectId, rosterIds)}
              >
                {hiddenAgentCount} hidden
              </button>
            {/snippet}
          </Tooltip>
        {/if}
        {#if agents.length > 0}
          {@const compactibleCount = compactibleAgentIds.length}
          <!-- The same two-step as each agent's own compact button, for the same
               reason, and with the count in the armed label and tooltip: this
               spends several turns' worth of tokens at once, and the count is
               the thing worth seeing before the second click. `aria-disabled`
               rather than `disabled` when nothing is eligible, so hovering still
               opens the tooltip that says why. -->
          {#snippet compactAllButton(props: Record<string, unknown>, armed: boolean)}
            {@const closeOnLeave = triggerHandler(props, "onpointerleave")}
            {@const closeOnBlur = triggerHandler(props, "onblur")}
            <button
              {...props}
              type="button"
              class={armed
                ? cn(ICON_BUTTON_ON_PANEL_CLASS, "text-accent")
                : cn(
                    ICON_BUTTON_ON_PANEL_CLASS,
                    compactibleCount === 0 &&
                      "hover:text-muted cursor-not-allowed opacity-40 hover:bg-transparent",
                  )}
              aria-label={armed
                ? `Compact ${agentCount(compactibleCount)} now`
                : "Compact all agents"}
              aria-disabled={compactibleCount === 0 ? "true" : undefined}
              data-armed={armed ? "true" : "false"}
              data-testid="sidebar-compact-all"
              onclick={() => {
                if (compactibleCount === 0) return;
                if (armed) {
                  void startCompactAll();
                } else {
                  compactAllArmed = true;
                  compactAllTooltipOpen = true;
                }
              }}
              onpointerleave={(event) => {
                closeOnLeave?.(event);
                disarmCompactAll();
              }}
              onblur={(event) => {
                closeOnBlur?.(event);
                disarmCompactAll();
              }}
            >
              {#if armed}
                <Check size={14} strokeWidth={2.2} aria-hidden="true" />
              {:else}
                <RotateCcw size={14} strokeWidth={1.8} aria-hidden="true" />
              {/if}
            </button>
          {/snippet}
          {#if compactAllArmed && compactibleCount > 0}
            <Tooltip
              label={`Compact ${agentCount(compactibleCount)}?`}
              side="bottom"
              bind:open={compactAllTooltipOpen}
            >
              {#snippet trigger(props)}
                {@render compactAllButton(props, true)}
              {/snippet}
            </Tooltip>
          {:else}
            <Tooltip side="bottom" reopen="fresh-hover">
              {#snippet trigger(props)}
                {@render compactAllButton(props, false)}
              {/snippet}
              <div class="max-w-xs space-y-1 text-[13px]">
                {#if compactAllBlockReason !== null}
                  <p class="font-medium">Compact every conversation</p>
                  <p class="text-primary-fg/70">{compactAllBlockReason}</p>
                {:else if compactibleCount === 0}
                  <p class="font-medium">Nothing to compact</p>
                  <p class="text-primary-fg/70">
                    Every agent was just compacted, hasn't been used yet, or can't compact.
                  </p>
                {:else}
                  <p class="font-medium">Compact every conversation</p>
                  <p class="text-primary-fg/70">
                    Compacts {agentCount(compactibleCount)}, skipping any just compacted or never
                    used. Each runs as a turn and queues if its agent is busy.
                  </p>
                {/if}
              </div>
            </Tooltip>
          {/if}
          <Tooltip label={allExpanded ? "Collapse all" : "Expand all"} side="bottom">
            {#snippet trigger(props)}
              <button
                {...props}
                type="button"
                class={ICON_BUTTON_ON_PANEL_CLASS}
                aria-label={allExpanded ? "Collapse all agents" : "Expand all agents"}
                data-testid="sidebar-toggle-all"
                onclick={toggleAll}
              >
                <ExpandCollapseIcon expanded={allExpanded} size={14} />
              </button>
            {/snippet}
          </Tooltip>
        {/if}
        {#if onAddAgent && !projectArchived}
          <Tooltip label="Add agent" side="bottom">
            {#snippet trigger(props)}
              <button
                {...props}
                type="button"
                class={ICON_BUTTON_ON_PANEL_CLASS}
                aria-label="Add agent"
                data-testid="sidebar-add-agent"
                onclick={onAddAgent}
              >
                <PlusIcon />
              </button>
            {/snippet}
          </Tooltip>
        {/if}
      </div>
    {/snippet}

    {#if agents.length === 0}
      <p class="text-muted px-3 py-3 text-xs">No agents in this project yet.</p>
    {/if}
    <div class="flex flex-col gap-1.5 px-2 pt-1 pb-2" bind:this={agentListEl}>
      {#each displayAgents as agent (agent.id)}
        {@const runtime = runtimes[agent.id]}
        {@const context = contextOccupancy(agent)}
        {@const agentSelection = selectionForAgent(agent)}
        {@const effortSupport = effortSupportFor(agent.harness, agent.model)}
        {@const emptySelection =
          agent.model === null &&
          agent.effort === null &&
          agent.model_choices.length === 0 &&
          agent.effort_choices.length === 0}
        {@const isCollapsed = layout.agentCardCollapsedFor(projectId, agent.id)}
        {@const activity = agentActivity(projectId, agent, agents)}
        {@const phrase = activityPhrase(activity)}
        {@const active = isActive(agent.id)}
        {@const recipientSelected = !workflowActive && recipientSelection.includes(agent.id)}
        {@const sessionInfo = sessionInfoByAgent[agent.id]}
        {@const confirmingRemove = removeConfirmAgentId === agent.id}
        <!-- A native button cannot contain the card's controls. The focusable
             composite surface mirrors its pointer toggle on Enter/Space, while
             each nested control keeps its own semantics. -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div
          class={cn(
            "group bg-raised hover:ring-active focus-visible:ring-focus relative cursor-pointer rounded-lg px-2.5 py-2 transition-shadow hover:shadow-sm hover:ring-1 focus-visible:ring-1 focus-visible:outline-none",
            recipientSelected && "ring-accent hover:ring-accent ring-1",
            dragState?.started === true &&
              dragState.agentId === agent.id &&
              "ring-accent/60 relative z-10 shadow-lg ring-1",
          )}
          data-testid="sidebar-agent"
          data-agent-id={agent.id}
          data-collapsed={isCollapsed}
          data-recipient-selected={recipientSelected}
          tabindex="0"
          aria-label={`${agent.name}, ${phrase === null ? "" : `${phrase}, `}${isCollapsed ? "collapsed" : "expanded"}. Press Enter or Space to toggle details.`}
          data-activity={activity.kind}
          use:agentRowPointerActions={agent.id}
          animate:flip={{ duration: dragState?.started === true ? 0 : 150 }}
        >
          <div class="flex items-center justify-between gap-1">
            {#if editingAgentId === agent.id}
              <!-- Edit mode swaps the whole left side: an <input> can't nest in
                   the collapse-toggle <button>, and the harness icon becomes a
                   save (check) button. Blur cancels (never persist on blur); the
                   save button's mousedown-preventDefault keeps focus so its click
                   commits before blur-cancel can fire. -->
              <input
                use:focusSelect
                bind:value={draftName}
                autocorrect="off"
                autocapitalize="off"
                spellcheck="false"
                class={cn(
                  "text-fg border-border bg-panel h-6 min-w-0 flex-1 rounded border px-1.5 text-[13px] font-semibold",
                  "focus-visible:ring-focus focus-visible:ring-1 focus-visible:outline-none",
                  renameMessage && "border-status-failed",
                )}
                aria-label="Agent name"
                aria-invalid={!renameValidation.ok}
                aria-describedby={renameError ? `agent-rename-error-${agent.id}` : undefined}
                data-testid="agent-rename-input"
                onkeydown={(event) => onRenameKeydown(event, agent)}
                onblur={cancelEdit}
              />
              <Tooltip label="Save" side="bottom">
                {#snippet trigger(props)}
                  <button
                    {...props}
                    type="button"
                    class={cn(
                      ICON_BUTTON_CLASS,
                      "shrink-0 disabled:cursor-not-allowed disabled:opacity-50",
                    )}
                    disabled={!canSave}
                    aria-label="Save name"
                    data-testid="agent-rename-save"
                    onmousedown={(event) => event.preventDefault()}
                    onclick={() => void commitEdit(agent)}
                  >
                    <svg
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      stroke-width="2"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      class="h-4 w-4"
                      aria-hidden="true"
                    >
                      <path d="M20 6 9 17l-5-5" />
                    </svg>
                  </button>
                {/snippet}
              </Tooltip>
            {:else}
              {@const agentHidden = isAgentHidden(projectId, rosterIds, agent.id)}
              <button
                type="button"
                class="text-muted hover:text-fg hover:bg-control-hover focus-visible:ring-focus inline-flex h-6 w-5 shrink-0 items-center justify-center rounded-full focus-visible:ring-1 focus-visible:outline-none"
                aria-label={isCollapsed ? `Expand ${agent.name}` : `Collapse ${agent.name}`}
                aria-expanded={!isCollapsed}
                data-testid="agent-collapse-toggle"
                onclick={() => toggleCollapsed(agent.id)}
              >
                {#if isCollapsed}
                  <ChevronRight size={13} strokeWidth={1.8} aria-hidden="true" />
                {:else}
                  <ChevronDown size={13} strokeWidth={1.8} aria-hidden="true" />
                {/if}
              </button>
              <!-- The reserved action gutter narrows this column, so a long
                   name clips and needs a recovery path. `TruncatedText` is that
                   path and only that path: it measures actual clipping, so a
                   name that fits raises no tooltip repeating text the user can
                   already read. Keyboard users get the full name from the
                   card's own `aria-label`, which is why the tooltip is not
                   focusable. `data-testid` stays on the text span itself —
                   `cardClickToggles` and double-click-to-rename both resolve
                   through `closest('[data-testid="agent-name"]')`. -->
              <div class="flex min-h-7 min-w-0 flex-1 items-center text-left">
                <TruncatedText
                  text={agent.name}
                  class="text-fg cursor-text text-[13px] font-semibold"
                  testid="agent-name"
                />
              </div>
              <!-- No `gap`: a flex gap is charged for a zero-width child too,
                   which would leave a residual gutter exactly like the one this
                   cluster stopped reserving. Each control carries its own
                   `ml-0.5`, applied only when it is revealed. -->
              <div class="flex shrink-0 items-center">
                <Tooltip
                  label={agentHidden ? `Show ${agent.name}` : `Hide ${agent.name} (⌥-click: solo)`}
                  delayDuration={800}
                  reopen="fresh-hover"
                >
                  {#snippet trigger(props)}
                    <button
                      {...props}
                      type="button"
                      class={cn(
                        ICON_BUTTON_CLASS,
                        "shrink-0",
                        // The eye stays visible while the agent is hidden (it's
                        // the state indicator, and a hidden agent's card must
                        // say so without being hovered); otherwise it collapses
                        // to nothing like the rest of the cluster.
                        agentHidden
                          ? "text-muted ml-0.5"
                          : cn(CONTROL_COLLAPSED, CONTROL_REVEAL_ICON_BUTTON),
                      )}
                      aria-label={agentHidden ? `Show ${agent.name}` : `Hide ${agent.name}`}
                      aria-pressed={agentHidden}
                      data-testid="agent-visibility-toggle"
                      onclick={(event) => onVisibilityClick(agent, event)}
                    >
                      {#if agentHidden}
                        <EyeOff size={14} strokeWidth={1.8} aria-hidden="true" />
                      {:else}
                        <Eye size={14} strokeWidth={1.8} aria-hidden="true" />
                      {/if}
                    </button>
                  {/snippet}
                </Tooltip>
                <DropdownMenu
                  triggerClass={cn(
                    ICON_BUTTON_CLASS,
                    "shrink-0",
                    CONTROL_COLLAPSED,
                    CONTROL_REVEAL_ICON_BUTTON,
                  )}
                  triggerLabel={`Actions for ${agent.name}`}
                  triggerTestid="agent-actions-trigger"
                  contentTestid="agent-actions-menu"
                >
                  {#snippet trigger()}
                    <MoreHorizontal size={14} strokeWidth={1.8} aria-hidden="true" />
                  {/snippet}
                  {#if confirmingRemove}
                    <DropdownMenuItem
                      onSelect={() => cancelRemove(agent.id)}
                      closeOnSelect={false}
                      class="gap-2"
                      data-testid="agent-remove-cancel"
                    >
                      <X
                        size={14}
                        strokeWidth={1.8}
                        class="text-muted shrink-0"
                        aria-hidden="true"
                      />
                      Cancel delete
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      onSelect={() => void confirmRemove(agent)}
                      disabled={removingAgentId === agent.id}
                      class="text-status-failed gap-2"
                      data-testid="agent-remove-confirm"
                    >
                      <Check size={14} strokeWidth={1.8} class="shrink-0" aria-hidden="true" />
                      Confirm delete
                    </DropdownMenuItem>
                  {:else}
                    <DropdownMenuItem
                      onSelect={() => startEdit(agent)}
                      class="gap-2"
                      data-testid="agent-action-rename"
                    >
                      <Pencil
                        size={14}
                        strokeWidth={1.8}
                        class="text-muted shrink-0"
                        aria-hidden="true"
                      />
                      Rename
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      onSelect={() => toggleCollapsed(agent.id)}
                      class="gap-2"
                      data-testid="agent-action-collapse"
                    >
                      <ExpandCollapseIcon
                        expanded={!isCollapsed}
                        size={14}
                        strokeWidth={1.8}
                        class="text-muted shrink-0"
                      />
                      {isCollapsed ? "Expand" : "Collapse"}
                    </DropdownMenuItem>
                    {#if active}
                      <DropdownMenuItem
                        onSelect={() => stopAgent(agent.id)}
                        class="text-status-failed gap-2"
                        data-testid="agent-action-stop"
                      >
                        <Square size={14} strokeWidth={1.8} class="shrink-0" aria-hidden="true" />
                        Stop agent
                      </DropdownMenuItem>
                    {/if}
                    {#if supportsContextReport(agent.harness)}
                      <!-- Gated on the same rule as the card's icon: the menu
                           is a second door to one action, and a report queued
                           from here would sit behind the agent's backlog just
                           the same. -->
                      <DropdownMenuItem
                        onSelect={() => openContextBreakdown(agent.id)}
                        disabled={!canOpenContextBreakdown(agent.id)}
                        class="gap-2"
                        data-testid="agent-action-context-breakdown"
                      >
                        <ChartPie
                          size={14}
                          strokeWidth={1.8}
                          class="text-muted shrink-0"
                          aria-hidden="true"
                        />
                        Context breakdown…
                      </DropdownMenuItem>
                    {/if}
                    {#if supportsManualCompaction(agent.harness)}
                      <!-- Never disabled while busy: a compaction queues behind
                           the running turn like any other work, so greying it out
                           would refuse something the backend accepts. -->
                      <DropdownMenuItem
                        onSelect={() => void startCompaction(agent.id)}
                        class="gap-2"
                        tooltipContent={compactTooltipContent}
                        disabled={projectArchived}
                        data-testid="agent-action-compact"
                      >
                        <RotateCcw
                          size={14}
                          strokeWidth={1.8}
                          class="text-muted shrink-0"
                          aria-hidden="true"
                        />
                        Compact context
                      </DropdownMenuItem>
                    {/if}
                    {#if supportsForkWithoutTurn(agent.harness)}
                      {@const forkBlock = menuForkBlock(agent)}
                      <DropdownMenuItem
                        onSelect={() => void forkFromMenu(agent)}
                        disabled={forkBlock !== null}
                        tooltip={forkBlock ??
                          `Create a new agent with ${agent.name}'s conversation so far, idle in its own pane. Nothing is sent.`}
                        class="gap-2"
                        data-testid="agent-action-fork"
                      >
                        <GitBranch
                          size={14}
                          strokeWidth={1.8}
                          class="text-muted shrink-0"
                          aria-hidden="true"
                        />
                        Fork
                      </DropdownMenuItem>
                    {/if}
                    {#if sessionInfo?.resume_command}
                      <DropdownMenuItem
                        onSelect={() => openResume(agent.id)}
                        class="gap-2"
                        data-testid="agent-action-resume"
                      >
                        <Terminal
                          size={14}
                          strokeWidth={1.8}
                          class="text-muted shrink-0"
                          aria-hidden="true"
                        />
                        Resume in terminal
                      </DropdownMenuItem>
                    {/if}
                    {#if sessionInfo?.session_file}
                      <DropdownMenuItem
                        onSelect={() => void openSessionFile(agent)}
                        class="gap-2"
                        data-testid="agent-action-open-session"
                      >
                        <FileText
                          size={14}
                          strokeWidth={1.8}
                          class="text-muted shrink-0"
                          aria-hidden="true"
                        />
                        <!-- Codex compresses a file nobody has used for a week; the
                             editor then gets a decompressed copy, which won't update. -->
                        {sessionInfo.session_file_compressed
                          ? "Open copy of session file"
                          : "Open session file"}
                      </DropdownMenuItem>
                    {/if}
                    {#if canConfigureSelection(agent)}
                      <DropdownMenuItem
                        onSelect={() => openSelectionSettings(agent)}
                        disabled={selectionBusy(agent.id)}
                        class="gap-2"
                        data-testid="agent-selection-settings"
                      >
                        <SlidersHorizontal
                          size={14}
                          strokeWidth={1.8}
                          class="text-muted shrink-0"
                          aria-hidden="true"
                        />
                        Model settings…
                      </DropdownMenuItem>
                    {/if}
                    <!-- Pane assignment. Move, never copy: an agent can belong
                         to at most one pane. Listed flat (no submenu): a
                         project realistically has a handful of panes. -->
                    {#if paneLayout.panes.length > 1}
                      {@const ownPaneId = paneOfAgent(projectId, rosterIds, agent.id)?.id}
                      {#each paneLayout.panes.filter((p) => p.id !== ownPaneId) as pane (pane.id)}
                        <DropdownMenuItem
                          onSelect={() => {
                            moveAgentToPane(projectId, rosterIds, agent.id, pane.id);
                            selectAgent(projectId, agent.id);
                          }}
                          class="gap-2"
                          data-testid={`agent-move-to-pane-${pane.id}`}
                        >
                          <Columns2
                            size={14}
                            strokeWidth={1.8}
                            class="text-muted shrink-0"
                            aria-hidden="true"
                          />
                          Move to {pane.name}
                        </DropdownMenuItem>
                      {/each}
                    {/if}
                    {#if agents.length > 1}
                      <DropdownMenuItem
                        onSelect={() => {
                          moveAgentToNewPane(projectId, rosterIds, agent.id);
                          selectAgent(projectId, agent.id);
                        }}
                        class="gap-2"
                        data-testid="agent-move-to-new-pane"
                      >
                        <Columns2
                          size={14}
                          strokeWidth={1.8}
                          class="text-muted shrink-0"
                          aria-hidden="true"
                        />
                        Move to new pane
                      </DropdownMenuItem>
                    {/if}
                    {#if !active}
                      <DropdownMenuItem
                        onSelect={() => startRemove(agent)}
                        closeOnSelect={false}
                        class="text-status-failed gap-2"
                        data-testid="agent-action-remove"
                        tooltip="Deletes Switchboard's files for this agent; underlying session files are kept, and its responses are removed from the conversation."
                      >
                        <Trash2 size={14} strokeWidth={1.8} class="shrink-0" aria-hidden="true" />
                        Delete agent
                      </DropdownMenuItem>
                    {/if}
                  {/if}
                </DropdownMenu>
                <ActivityRing
                  state={activity.kind === "working" || activity.kind === "waiting"
                    ? activity.kind
                    : "idle"}
                  class="ml-0.5"
                >
                  <HarnessIcon harness={agent.harness} size="md" testid="agent-harness-icon" />
                </ActivityRing>
                {#if agents.length > 1}
                  <span
                    class={cn(
                      "text-muted flex h-4 w-3 shrink-0 cursor-grab touch-none items-center justify-center active:cursor-grabbing",
                      // A grip mid-drag stays put: collapsing the control the
                      // pointer is holding would yank the card out from under
                      // the gesture.
                      dragState?.agentId === agent.id
                        ? "ml-0.5"
                        : cn(CONTROL_COLLAPSED, CONTROL_REVEAL_GRIP),
                    )}
                    data-testid="agent-drag-grip"
                    data-agent-card-control
                    aria-hidden="true"
                    use:gripDrag={agent.id}
                  >
                    <GripVertical size={12} strokeWidth={1.8} />
                  </span>
                {/if}
              </div>
            {/if}
          </div>
          {#if sessionInfoError?.agentId === agent.id}
            <div class="text-status-failed mt-1 text-xs" data-testid="agent-actions-error">
              Couldn't read session state: {sessionInfoError.message}
            </div>
          {/if}
          {#if editingAgentId === agent.id && renameError}
            <div
              id={`agent-rename-error-${agent.id}`}
              class="text-status-failed mt-1 text-xs"
              data-testid="agent-rename-error"
            >
              {renameError}
            </div>
          {/if}
          {#if runtime?.hydration_error}
            {@const retryBlock = historyRetryBlock(agent)}
            <div class="mt-1 space-y-1" data-testid="agent-hydration-error">
              <!-- Clamp the inline reason to two lines: it keeps an
                     at-a-glance "why" without a long path-bearing error (the
                     `LoadTranscriptError::Io` message now names the session
                     file) ballooning the narrow card. The full verbatim text
                     stays available via Details. -->
              <div class="text-status-failed line-clamp-2 text-xs break-words">
                history failed to load: {runtime.hydration_error}
              </div>
              <div class="flex items-center gap-3 text-xs">
                {#if retryBlock === null}
                  <button
                    type="button"
                    class="text-accent hover:underline"
                    data-testid="agent-hydration-retry"
                    onclick={() => void retryAgentHistory(agent.id)}
                  >
                    Retry
                  </button>
                {:else}
                  <!-- `aria-disabled` rather than `disabled`, so hovering still
                       opens the tooltip that says why. -->
                  <Tooltip label={retryBlock}>
                    {#snippet trigger(props)}
                      <button
                        {...props}
                        type="button"
                        aria-disabled="true"
                        class="text-muted cursor-not-allowed"
                        data-testid="agent-hydration-retry"
                      >
                        Retry
                      </button>
                    {/snippet}
                  </Tooltip>
                {/if}
                <button
                  type="button"
                  class="text-muted hover:text-fg hover:underline"
                  data-testid="agent-hydration-details"
                  onclick={() => {
                    hydrationDetailsName = agent.name;
                    hydrationDetailsError = runtime.hydration_error ?? "";
                    hydrationDetailsOpen = true;
                  }}
                >
                  Details
                </button>
              </div>
            </div>
          {/if}
          <!-- Selected model/effort is future-send intent, never observed
                 runtime history. The transcript footer owns the actual model
                 used by each completed turn. -->
          {#if canConfigureSelection(agent)}
            <div
              class="mt-1.5 flex min-w-0 flex-wrap items-center gap-1"
              data-testid="agent-selection"
            >
              {#if emptySelection}
                <span class="text-muted text-xs" data-testid="agent-selection-default">
                  Harness/session default
                </span>
              {:else if agent.model_choices.length > 0}
                <AgentSelectionChip
                  axis="model"
                  harness={agent.harness}
                  selection={agentSelection}
                  currentSize={currentSize(agent.id)}
                  busy={selectionBusy(agent.id)}
                  onActivate={(selection) => void activateSelection(agent, selection)}
                />
              {:else if agent.model === null && SUPPORTS_MODEL_SELECTION[agent.harness]}
                <span class="text-muted text-xs" data-testid="agent-model-default">
                  Model: Harness/session default
                </span>
              {/if}
              {#if agent.effort_choices.length > 0 && effortSupport.kind !== "none"}
                <AgentSelectionChip
                  axis="effort"
                  harness={agent.harness}
                  selection={agentSelection}
                  busy={selectionBusy(agent.id)}
                  onActivate={(selection) => void activateSelection(agent, selection)}
                />
              {:else if !emptySelection && agent.effort === null && effortSupport.kind !== "none" && SUPPORTS_EFFORT_SELECTION[agent.harness]}
                <span class="text-muted text-xs" data-testid="agent-effort-default">
                  Effort: Harness/session default
                </span>
              {/if}
              {#if SUPPORTS_COMPACTION_LIMIT[agent.harness]}
                <AgentSelectionChip
                  axis="limit"
                  harness={agent.harness}
                  selection={agentSelection}
                  currentSize={currentSize(agent.id)}
                  busy={selectionBusy(agent.id)}
                  onActivate={(selection) => void activateSelection(agent, selection)}
                />
              {/if}
            </div>
          {/if}
          {#if selectionSaveErrors[agent.id]}
            <p class="text-status-failed mt-1 text-xs" data-testid="agent-selection-save-error">
              {selectionSaveErrors[agent.id]}
            </p>
          {/if}
          <!-- Clean-hide convention: every metadata cell above and below is
                 presence-gated, so a value a harness never reports simply never
                 renders — no blank label, no empty bar, no "—" placeholder. These
                 absences are correct, not gaps: some harnesses expose no `context_window`
                 (the bar below never renders for it), and Antigravity reports no
                 cost / quota / context at all. A transient absence (a fresh agent
                 pre-first-turn) hides identically to a permanent one; that's the
                 intended behavior, not a case to distinguish. -->
          {#if context !== undefined}
            <div class="mt-1.5 flex items-end gap-1.5" data-testid="agent-context-bar">
              <!-- "Context", not "Context used": the row carries two buttons
                     beside the meter and the longer label no longer fits — it
                     clipped by 11px at the default sidebar width, measured in
                     WebKit. Nothing is lost, since the detail beside it already
                     reads "121k / 1M 12%". Pinned by
                     `tests/browser/agent-context-row-fit.browser.test.ts`. -->
              <Tooltip
                label={contextTooltip(context)}
                side="top"
                delayDuration={SUPPLEMENTAL_TOOLTIP_DELAY}
                focusable={false}
              >
                {#snippet trigger(props)}
                  <div {...props} class="min-w-0 flex-1" data-testid="agent-context-meter">
                    <Meter
                      label="Context"
                      value={context.compactionLimitFraction}
                      detail="{formatTokens(context.usedTokens)} / {formatTokens(
                        context.compactionLimitTokens,
                      )}"
                    />
                  </div>
                {/snippet}
              </Tooltip>
              {#if supportsContextReport(agent.harness)}
                <!-- The meter says how full; this asks for a fresh breakdown
                     and opens the result panel immediately. -->
                {@const breakdownAvailable = canOpenContextBreakdown(agent.id)}
                <Tooltip
                  label={breakdownAvailable
                    ? "Context breakdown"
                    : "Context breakdown — available when the agent is idle"}
                  side="top"
                >
                  {#snippet trigger(props)}
                    <button
                      {...props}
                      type="button"
                      class={cn(
                        ICON_BUTTON_CLASS,
                        "-mb-0.5 h-5 w-5",
                        "disabled:opacity-40 disabled:hover:bg-transparent",
                      )}
                      aria-label="Context breakdown"
                      disabled={!breakdownAvailable}
                      data-testid="agent-context-breakdown-button"
                      onclick={() => openContextBreakdown(agent.id)}
                    >
                      <ChartPie size={14} strokeWidth={1.8} aria-hidden="true" />
                    </button>
                  {/snippet}
                </Tooltip>
              {/if}
              {#if supportsManualCompaction(agent.harness)}
                {@const armed = compactConfirmAgentId === agent.id}
                {#snippet compactButton(props: Record<string, unknown>, armed: boolean)}
                  {@const closeOnLeave = triggerHandler(props, "onpointerleave")}
                  {@const closeOnBlur = triggerHandler(props, "onblur")}
                  <button
                    {...props}
                    type="button"
                    class={armed
                      ? cn(ICON_BUTTON_CLASS, "text-accent -mb-0.5 h-5 w-5")
                      : cn(ICON_BUTTON_CLASS, "-mb-0.5 h-5 w-5")}
                    aria-label={armed ? "Compact now" : "Compact context"}
                    disabled={projectArchived}
                    data-armed={armed ? "true" : "false"}
                    data-testid="agent-compact-button"
                    onclick={() => {
                      if (projectArchived) return;
                      if (armed) {
                        void startCompaction(agent.id);
                      } else {
                        compactConfirmAgentId = agent.id;
                        compactConfirmTooltipOpen = true;
                      }
                    }}
                    onpointerleave={(event) => {
                      closeOnLeave?.(event);
                      disarmCompaction();
                    }}
                    onblur={(event) => {
                      closeOnBlur?.(event);
                      disarmCompaction();
                    }}
                  >
                    {#if armed}
                      <Check size={13} strokeWidth={2.2} aria-hidden="true" />
                    {:else}
                      <RotateCcw size={14} strokeWidth={1.8} aria-hidden="true" />
                    {/if}
                  </button>
                {/snippet}
                <!-- Two instances, not one with a swapped label. The primitive
                       closes a tooltip when its trigger is clicked and latches it
                       shut until a fresh pointer-enter — right for an ordinary
                       button, wrong here, where the click is exactly what needs
                       explaining and the pointer never leaves. Arming mounts a
                       second, unsuppressed tooltip already open. Disarms on
                       pointer leave rather than on a timer or an outside click:
                       the button is the only thing that armed it, so leaving it
                       is the clearest "I didn't mean that". -->
                {#if armed}
                  <Tooltip
                    label="Confirm compaction?"
                    side="top"
                    bind:open={compactConfirmTooltipOpen}
                  >
                    {#snippet trigger(props)}
                      {@render compactButton(props, true)}
                    {/snippet}
                  </Tooltip>
                {:else}
                  <Tooltip side="top" reopen="fresh-hover">
                    {#snippet trigger(props)}
                      {@render compactButton(props, false)}
                    {/snippet}
                    {@render compactTooltipContent()}
                  </Tooltip>
                {/if}
              {/if}
            </div>
          {/if}
          <!-- Below the context bar, or in its place when there is none, and
               above the expanded details so expanding never moves it. -->
          {#if activity.kind !== "idle"}
            {@render statusLine(activity)}
          {/if}
          {#if !isCollapsed}
            <!-- Per-turn cost is deliberately NOT shown on the card — it
                 renders inline per-message in the transcript (real-spend turns
                 only). There is no per-agent cost total (system-design §2): the
                 old accumulating `$` figure read as a running total but wasn't
                 one. Do not re-add it. The current overage *status* below stays
                 (Bucket-A "as of now" state). -->
            <AgentEnvironment inventory={runtime?.meta?.inventory} asOf={runtime?.meta_as_of} />
          {/if}
          {#if forkInFlightFrom(agent.id)}
            <div class="text-muted mt-1 text-xs" data-testid="agent-fork-pending">
              Creating a fork of {agent.name}…
            </div>
          {/if}
          {#if forkError?.agentId === agent.id}
            <div class="text-status-failed mt-1 text-xs" data-testid="agent-fork-error">
              Couldn't fork {agent.name}: {forkError.message}
            </div>
          {/if}
          {#if openSessionError?.agentId === agent.id}
            <div class="text-status-failed mt-1 text-xs" data-testid="agent-open-session-error">
              Couldn't open session file: {openSessionError.message}
            </div>
          {/if}
          {#if removeError?.agentId === agent.id}
            <div class="text-status-failed mt-1 text-xs" data-testid="agent-remove-error">
              Couldn't delete agent: {removeError.message}
            </div>
          {/if}
          {#if reorderError?.agentId === agent.id}
            <div class="text-status-failed mt-1 text-xs" data-testid="agent-reorder-error">
              Couldn't reorder agents: {reorderError.message}
            </div>
          {/if}
        </div>
      {/each}
    </div>
  </SidebarSection>
  <HarnessUsage />
</SidebarPanel>

<ContextBreakdown
  open={breakdownAgent !== undefined}
  onClose={() => (breakdownAgentId = null)}
  agentName={breakdownAgent?.name ?? ""}
  report={breakdownAgentId === null ? undefined : runtimes[breakdownAgentId]?.last_context_report}
  at={breakdownAgentId === null ? null : runtimes[breakdownAgentId]?.last_context_report_at}
  request={breakdownAgentId === null
    ? undefined
    : runtimes[breakdownAgentId]?.context_report_request}
/>

<Dialog
  bind:open={resumeOpen}
  onClose={closeResume}
  title="Resume in terminal"
  contentClass="max-w-lg"
>
  <div class="space-y-3" data-testid="resume-panel">
    <p class="text-muted text-xs">
      Run this in your terminal to resume this session interactively.
    </p>
    <div class="flex items-center gap-2">
      {#if resumeCommand?.ok}
        <code
          class="bg-panel text-fg min-w-0 flex-1 rounded-md px-2.5 py-2 font-mono text-xs leading-5 break-all whitespace-pre-wrap"
          data-testid="resume-command">{resumeCommand.text}</code
        >
      {:else}
        <p
          class={cn(
            "bg-panel min-w-0 flex-1 rounded-md px-2.5 py-2 text-xs leading-5",
            resumeCommand === null ? "text-muted" : "text-status-failed",
          )}
          role="status"
          data-testid="resume-command-unavailable"
        >
          {resumeCommand === null
            ? "Loading the command…"
            : `Couldn't get the command: ${resumeCommand.reason}`}
        </p>
      {/if}
      <CopyButton
        text={resumeCommand?.ok ? resumeCommand.text : ""}
        disabled={!resumeCommand?.ok}
        label="Copy command"
        testid="resume-copy"
        class="shrink-0"
      />
      <Tooltip label={`Run in ${preferences.terminal_app}`} side="top">
        {#snippet trigger(props)}
          <button
            {...props}
            type="button"
            class={cn(
              ICON_BUTTON_CLASS,
              "shrink-0 disabled:opacity-40 disabled:hover:bg-transparent",
            )}
            disabled={!resumeCommand?.ok ||
              resumeLaunching ||
              (resumeAgent !== null && isActive(resumeAgent.id))}
            aria-label={`Run in ${preferences.terminal_app}`}
            data-testid="resume-run-terminal"
            onclick={() => void launchResumeInTerminal()}
          >
            <Terminal size={16} strokeWidth={1.5} aria-hidden="true" />
          </button>
        {/snippet}
      </Tooltip>
    </div>
    {#if resumeLaunchError !== null}
      <p class="text-status-failed text-xs" data-testid="resume-launch-error">
        Couldn't open terminal: {resumeLaunchError}
      </p>
    {/if}
    {#if resumeAgent !== null && isActive(resumeAgent.id)}
      <p class="text-status-failed text-xs" data-testid="resume-warning-active">
        ⚠ Switchboard is currently driving this session — stop the agent before running this
        command, or two processes will write one session file and corrupt it.
      </p>
    {:else}
      <p class="text-muted text-xs" data-testid="resume-warning">
        ⚠ While this terminal session is open, don't send to this agent in Switchboard — two
        processes writing one session file can corrupt it.
      </p>
    {/if}
  </div>
</Dialog>

<ErrorDetailsDialog
  bind:open={hydrationDetailsOpen}
  title={`Couldn't load ${hydrationDetailsName}'s history`}
  message="This agent's history failed to load. The exact error is below — copy it into a bug report."
  details={hydrationDetailsError}
/>

<!-- Selection changes apply to future sends; queued sends retain the values
     they captured when submitted. -->
<Dialog
  open={editingAgent !== null}
  onClose={closeChange}
  title="Model settings"
  contentClass="max-w-[612px]"
  dismissible={!editBusy}
>
  <div class="space-y-3" data-testid="change-selection-panel">
    {#if editingAgent !== null}
      <AgentSelectionEditor
        harness={editingAgent.harness}
        selection={editSelection}
        context="current"
        validateActivePair={activePairChanged}
        currentSize={editingSize}
        {openingLimit}
        onChange={(selection) => (editSelection = draftSelection(selection))}
        disabled={editBusy}
        testidPrefix="change-selection"
      />
    {/if}
    {#if editSwitchNote !== null}
      <p class="text-fg text-xs leading-relaxed" role="status" data-testid="change-switch-note">
        {editSwitchNote}
      </p>
    {/if}
    <p class="text-muted text-xs leading-relaxed">
      The active configuration applies to new messages. Already queued messages keep their original
      configuration.
    </p>
    {#if editError}
      <p class="text-status-failed text-xs" data-testid="change-error">{editError}</p>
    {/if}
    <div class="flex justify-end gap-2">
      <Button
        variant="secondary"
        size="sm"
        class="w-24"
        data-testid="change-cancel"
        disabled={editBusy}
        onclick={closeChange}
      >
        Cancel
      </Button>
      <Button
        size="sm"
        class="w-24"
        data-testid="change-save"
        disabled={editBusy || !canSaveSelection}
        onclick={() => void submitChange()}
      >
        {editBusy ? "Saving…" : "Save"}
      </Button>
    </div>
  </div>
</Dialog>
