// Workspace-level app state: the set of working directories, the flat
// cross-directory project list, the displayed project, per-project agent
// rosters, and the per-project hydrated conversation overlay.
//
// **Ownership split (decompose model — see `./unified.ts`).** This module owns
// the *project-level* overlay: journal-sourced historical **user messages**
// (grouped by `send_id`) and **outcome markers** (failed/cancelled). It does
// NOT own agent-turn content — that lives in the per-agent `transcripts` /
// `runtimes` maps in `./index.svelte`, both for live streaming and for hydrated
// history (regrouped from `load_project_conversation`'s `agent_turn` items and
// fed through the existing per-agent hydrate path, so the right sidebar's
// per-agent cost/context derivation keeps working).
//
// **Eager registry, lazy everything else.** `loadWorkspace` eagerly fetches the
// cheap, lock-free registry (directory list + flat project list). Per-project
// agent rosters, the inter-process project lock, listener registration, and
// transcript hydration are all deferred to first activation (`activateProject`)
// — locking every project at startup would scale lock count with total project
// count and stop a second process from opening anything.
//
// **Switching is display-only.** `activateProject` sets `selection.activeProjectId`
// immediately; it never tears down listeners, so a backgrounded project's
// agents keep streaming into their per-agent state. (Nothing streams across a
// restart — harness subprocesses die with the app — so "background keeps
// running" is strictly a within-session statement.) The backend
// `set_active_project` is re-issued on every switch because `create_agent` /
// `attach_agent` target the backend's active project.

import * as api from "$lib/api";
import type {
  AgentId,
  ActivationFailure,
  AgentRecord,
  AgentSelection,
  AgentSelectionChanges,
  AgentSessionFingerprint,
  DesktopSyncAck,
  DesktopSyncFork,
  DesktopSyncRequest,
  ConversationItem,
  HarnessKind,
  LoadedTurn,
  ProjectId,
  ProjectListing,
  SendId,
  SessionFingerprint,
} from "$lib/types";
import { tick, untrack } from "svelte";
import { SvelteSet } from "svelte/reactivity";
import { harnessAvailability, settledHarnessAvailability } from "$lib/harnessAvailability.svelte";
import { AUTO_SEED_ON_NEW_PROJECT } from "$lib/harnessDisplay";
import { defaultAgentNameForSelection, selectionForNewAgent } from "$lib/agentSelection";
import { loadPreferences, preferences } from "$lib/preferences.svelte";
import {
  compareIsoTimestampsDescending,
  currentIsoTimestamp,
  isIsoTimestampAfter,
  isIsoTimestampBefore,
} from "$lib/utils";
import { buildLiveSendsMap } from "$lib/state/liveSends";
import { draftAttachmentPaths } from "$lib/state/composeStore";
import { layout } from "$lib/layout.svelte";
import { supportsForkWithoutTurn } from "$lib/harnessCapabilities";
import {
  agentIsWorking,
  applyAgentHydrate,
  isListening,
  registerAgent,
  runtimes,
  setAgentIdleHook,
  setDispatchFailedHook,
  setTurnTerminalHook,
  transcripts,
  unregisterAgents,
} from "./index.svelte";
import {
  forgetProjects,
  hasTrackedActivity,
  isFlushing,
  noteProjectStates,
} from "./sendCompletion";
import { clearReadingMode, forgetReadingMode, isReadingMode } from "./readingMode.svelte";
import {
  refreshRuns,
  setWorkflowTerminalHook,
  subscribeProjectWorkflows,
  unsubscribeProjectWorkflows,
  workflowRunHasEnded,
  workflowRuns,
} from "$lib/state/workflows.svelte";
import {
  assignAgentToFirstVisibleEmptyPane,
  createEmptyPane,
  moveAgentToPane,
  paneOfAgent,
  revealPane,
} from "$lib/state/transcriptPanes.svelte";

/// Per-project hydrated overlay. `items` holds only `user_message` and
/// `outcome` kinds (agent content is routed to per-agent state); `status`
/// drives a loading indicator on first activation and a project-level error
/// state when the merged-conversation load fails outright.
export type ProjectConversationState = {
  items: ConversationItem[];
  status: "pending" | "loading" | "complete" | "failed";
  /// Verbatim error text when `status === "failed"` (the merged-conversation
  /// load rejected outright). Retained — not just logged — so the transcript
  /// region can surface it with a copyable Details affordance and a Retry.
  /// Absent in every non-failed state.
  error?: string;
};

export type ActivationResult = "activated" | "superseded" | "failed";

/// Whether user-global view-state (archiving) persists this session.
/// `persistable === false` means an existing `workspace.yaml` couldn't be read
/// at startup — surfaced distinctly from a fresh install.
export const workspace = $state<{ persistable: boolean }>({ persistable: true });

/// The flat cross-directory project list, sorted desc by `last_activity`.
export const projects = $state<{ list: ProjectListing[] }>({ list: [] });

/// Project-scoped deletion lifecycle shared by every deletion surface. Pending
/// is reactive UI state; the private promise registry below provides the
/// single-flight guarantee. Errors persist until dismissed or retried so a
/// failure remains visible even if the user navigates while deletion is in
/// flight.
export const projectDeletions = $state<{
  pending: Record<ProjectId, true>;
  errors: Record<ProjectId, string>;
}>({ pending: {}, errors: {} });
// Promise identity is non-rendering bookkeeping; `projectDeletions.pending`
// is the reactive projection consumed by components.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const projectDeletionPromises = new Map<ProjectId, Promise<void>>();

export function dismissProjectDeletionError(projectId: ProjectId): void {
  delete projectDeletions.errors[projectId];
}

/// The displayed project. Display-only — switching does not stop other
/// projects' agents or tear down their event subscriptions.
///
/// `activationFailure` holds a typed kind plus diagnostic message when opening
/// the displayed project failed (locked by another process, directory went
/// unavailable, removed concurrently). It always pertains to the current
/// `activeProjectId`: cleared on every (re)activation and switch, set only on
/// the current one's failure.
/// The center pane renders a retry affordance instead of an endless loading
/// state when it's set.
///
/// `loadingProjectId` is set during a project switch so the sidebar/header can
/// paint the new selection before a large transcript is derived and rendered.
export const selection = $state<{
  activeProjectId: ProjectId | null;
  activationFailure: ActivationFailure | null;
  loadingProjectId: ProjectId | null;
}>({ activeProjectId: null, activationFailure: null, loadingProjectId: null });

/// Per-project agent rosters, populated lazily on first activation.
export const agentsByProject = $state<Record<ProjectId, AgentRecord[]>>({});

/// The record for `agentId`, from whichever project roster holds it.
function agentRecordById(agentId: AgentId): AgentRecord | undefined {
  return Object.values(agentsByProject)
    .flat()
    .find((candidate) => candidate.id === agentId);
}

/// Harnesses whose agent failed to auto-create on the just-created project,
/// with the reason. Surfaced as a dismissible banner so a partial failure (the
/// project opens, but one expected agent is missing) is visible rather than
/// silent. Transient and event-scoped: cleared on every project (re)activation,
/// repopulated only by `createProjectAndActivate`.
export const agentCreationFailures = $state<{ harness: HarnessKind; error: string }[]>([]);

/// Set when auto-create had to seed before the login-shell PATH resolved, so the
/// agent set may be incomplete. Surfaced as a dismissible banner rather than
/// logged: a project quietly missing an agent is worse than one visibly missing
/// it, because the user has no way to know which agent should have been there.
/// Same lifecycle as `agentCreationFailures` — cleared on every (re)activation.
export const seedPathUnresolved = $state<{ value: boolean }>({ value: false });

/// Dismiss the incomplete-seeding banner.
export function dismissSeedPathUnresolved(): void {
  seedPathUnresolved.value = false;
}

/// Per-project hydrated conversation overlays, keyed by project id.
export const conversations = $state<Record<ProjectId, ProjectConversationState>>({});

/// Projects that completed live work while the user was not viewing them.
export const backgroundCompletedProjectIds = $state<Record<ProjectId, true>>({});

/// Session-local response-completion activity. The backend listing remains the
/// durable baseline; this overlay preserves live completions observed after the
/// workspace registry was loaded, including across later registry refreshes.
export const projectActivityOverrides = $state<Record<ProjectId, string>>({});

/// First-activation guard: holds the in-flight load promise per project so
/// concurrent activations share one load, and so re-activation is a pure
/// display switch (roster + hydration already done).
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const loadStarted = new Map<ProjectId, Promise<void>>();

/// Per-project hydration guard. Sticky across success AND failure for the
/// session — parsers mint fresh `turn_id`s at parse time, so re-hydrating the
/// same project would duplicate its agent turns (same rationale as the
/// per-agent `hydrationAttempted` set).
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const hydrationStarted = new Set<ProjectId>();

/// Per-project session-file fingerprints captured at last hydration — the
/// baseline the staleness-refresh check diffs against to decide whether a
/// refresh-capable agent's file changed (the user continued the session in the
/// harness's own TUI). Non-reactive bookkeeping, like the guards above.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const sessionFingerprintBaseline = new Map<ProjectId, AgentSessionFingerprint[]>();

/// Projects with a staleness refresh in flight. `maybeRefreshProject` clears the
/// hydration guard before re-reading, so it can't rely on that guard for
/// re-entry protection; this self-guard keeps a second refresh from kicking off
/// a redundant concurrent re-read. Defense-in-depth — the sole caller is
/// `seq`-guarded and the keyed merge already makes a concurrent re-read
/// dup-safe — but it keeps the function safe for any future caller.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const refreshInFlight = new Set<ProjectId>();

/// Projects whose refresh was requested *while one was already running*, and so
/// must run again once it finishes.
///
/// Coalescing-by-dropping is right for the project-switch caller — that one
/// retries on the next switch, which happens constantly. It is wrong for a
/// completed compaction: the thing being fetched is the recap marker the harness
/// just wrote, the request that would be dropped is the only one that will ever
/// be made for it, and the in-flight read it lost to may have started before the
/// harness finished writing. Dropping it leaves the compaction row with no recap
/// beside it until the user switches projects.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const refreshRequestedAgain = new Set<ProjectId>();

/// Every `send_id` of a *this-session* send, taken from the **user** turns in
/// the per-agent slices. Used to keep the overlay to not-live-this-session
/// content: a re-read of the journal would otherwise re-surface a
/// `user_message`/`outcome` row for a live send, doubling the row the slice
/// already renders (`buildUnifiedRows` draws user rows from both the slices and
/// the overlay with no cross-source dedup).
///
/// **Must read user turns only.** Project hydration routes historical user
/// content to the *overlay* and only agent turns into slices — and those agent
/// turns carry the journal-joined `send_id` of the *historical* send they
/// answered. So a user turn in a slice can only have come from this-session
/// `dispatchUserTurn`; keying on `role === "user"` is the clean discriminator
/// between live and hydrated-historical sends. Collecting from agent turns too
/// would sweep up historical send ids and delete legitimate overlay prompts on
/// refresh. Empty on first hydrate (no live user turns), so this is a no-op
/// there and load-bearing only on refresh.
function liveSliceSendIds(projectId: ProjectId): Set<SendId> {
  // eslint-disable-next-line svelte/prefer-svelte-reactivity
  const ids = new Set<SendId>();
  for (const agent of agentsByProject[projectId] ?? []) {
    for (const turn of transcripts[agent.id] ?? []) {
      if (turn.role === "user" && turn.send_id !== undefined) ids.add(turn.send_id);
    }
  }
  return ids;
}

/// Whether a session file changed between two fingerprints. Gated on
/// `(source_path, modified_at, byte_len)` together — a moved file (a harness's
/// candidate selection), a touched mtime, or an appended byte length each count
/// as changed; absence on one side but not the other (file appeared/vanished) is
/// also a change.
function fingerprintChanged(
  a: SessionFingerprint | null | undefined,
  b: SessionFingerprint | null | undefined,
): boolean {
  if (a == null && b == null) return false;
  if (a == null || b == null) return true;
  return (
    a.source_path !== b.source_path || a.modified_at !== b.modified_at || a.byte_len !== b.byte_len
  );
}

function sortByActivity(list: ProjectListing[]): ProjectListing[] {
  return [...list].sort((a, b) => compareIsoTimestampsDescending(a.last_activity, b.last_activity));
}

function applyActivityOverrides(list: ProjectListing[]): ProjectListing[] {
  return sortByActivity(
    list.map((project) => {
      const override = projectActivityOverrides[project.id];
      return override !== undefined && isIsoTimestampAfter(override, project.last_activity)
        ? { ...project, last_activity: override }
        : project;
    }),
  );
}

export function recordProjectsActivityLocally(projectIds: ProjectId[], at: string): void {
  if (projectIds.length === 0) return;
  let changed = false;
  for (const id of projectIds) {
    if (!projects.list.some((project) => project.id === id)) continue;
    projectActivityOverrides[id] = at;
    changed = true;
  }
  if (changed) projects.list = applyActivityOverrides(projects.list);
}

export function nextUnreadCompletedProjectId(): ProjectId | null {
  const activeId = selection.activeProjectId;
  const unread = projects.list.filter(
    (project) => project.id !== activeId && project.id in backgroundCompletedProjectIds,
  );
  if (unread.length === 0) return null;
  return unread.reduce((oldest, project) =>
    isIsoTimestampBefore(project.last_activity, oldest.last_activity) ? project : oldest,
  ).id;
}

export function liveProjectSends(projectId: ProjectId): Map<SendId, AgentId[]> {
  return buildLiveSendsMap(agentsByProject[projectId] ?? [], runtimes, transcripts);
}

/// Whether a project has nothing left running — the single definition of "this
/// project finished", shared by the projects-sidebar row, the
/// background-completed observer, and the completion-notification boundary.
/// One predicate so those consumers cannot drift apart, which they had.
///
/// **Both clauses are required.** `liveProjectSends` alone is not enough: a
/// workflow between steps, before its first dispatch, or held in the
/// failed/interrupted state has no live send and would read as idle. A
/// *held* failed run is genuinely idle (nothing is executing; it waits on the
/// user to dismiss it), which is why only `running` counts.
///
/// **This is a frontend-session observation, not backend-authoritative state.**
/// It answers "nothing running that this session knows about" — a project whose
/// roster this session never loaded reports idle regardless of what the backend
/// is doing. Fine for the loaded-project UI that consumes it; do not treat it as
/// a truth claim about an arbitrary project id.
///
/// `liveSends` lets a caller that already computed the map for this project pass
/// it in rather than paying a second scan — it must be *that caller's current
/// reactive snapshot*, not a cached one, since `buildLiveSendsMap` walks the
/// transcript of every streaming agent and is re-derived on every chunk.
export function projectIsIdle(
  projectId: ProjectId,
  liveSends: Map<SendId, AgentId[]> = liveProjectSends(projectId),
): boolean {
  if (liveSends.size > 0) return false;
  return !(workflowRuns[projectId] ?? []).some((run) => run.status === "running");
}

const archivedActivity = $state<Record<ProjectId, api.ArchivedProjectActivity>>({});
type ArchiveActivityRead = {
  revision: number;
  request: number;
  timer?: ReturnType<typeof setTimeout>;
};
// Request identities and timers do not affect the rendered snapshot.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const archiveActivityReads = new Map<ProjectId, ArchiveActivityRead>();

function reconcileArchivedActivity(list: ProjectListing[]): void {
  const archives = new Map(
    list
      .filter((project) => project.archived)
      .map((project) => [project.id, project.archive_revision ?? 0]),
  );
  for (const [id, read] of archiveActivityReads) {
    if (archives.get(id) === read.revision) continue;
    forgetArchivedActivity(id);
  }
  for (const [id, revision] of archives) {
    if (archiveActivityReads.has(id)) continue;
    const read = { revision, request: 0 };
    archiveActivityReads.set(id, read);
    void refreshArchivedActivity(id, read);
  }
}

async function refreshArchivedActivity(
  projectId: ProjectId,
  read: ArchiveActivityRead,
): Promise<void> {
  clearTimeout(read.timer);
  const request = ++read.request;
  try {
    const result = await api.archivedProjectActivity(projectId);
    if (archiveActivityReads.get(projectId) !== read || read.request !== request || result == null)
      return;
    if (result.run_id !== null && workflowRunHasEnded(projectId, result.run_id))
      result.run_id = null;
    archivedActivity[projectId] = result;
    if (result.busy_agents.length > 0 || result.run_id !== null) {
      read.timer = setTimeout(() => void refreshArchivedActivity(projectId, read), 500);
    }
  } catch {
    if (archiveActivityReads.get(projectId) === read && read.request === request) {
      read.timer = setTimeout(() => void refreshArchivedActivity(projectId, read), 1000);
    }
  }
}

function forgetArchivedActivity(projectId: ProjectId): void {
  clearTimeout(archiveActivityReads.get(projectId)?.timer);
  archiveActivityReads.delete(projectId);
  delete archivedActivity[projectId];
}

setWorkflowTerminalHook((projectId, runId) => {
  const activity = archivedActivity[projectId];
  if (activity?.run_id !== runId) return;
  activity.run_id = null;
  if (activity.busy_agents.length === 0) {
    clearTimeout(archiveActivityReads.get(projectId)?.timer);
  }
});

export function activeArchiveWorkflowId(projectId: ProjectId): string | undefined {
  return (
    workflowRuns[projectId]?.find((run) => run.status === "running")?.run_id ??
    archivedActivity[projectId]?.run_id ??
    undefined
  );
}

export function archiveAgentWork(projectId: ProjectId): AgentId[] {
  const busy = new SvelteSet(archivedActivity[projectId]?.busy_agents ?? []);
  for (const agent of agentsByProject[projectId] ?? []) {
    const phase = runtimes[agent.id]?.context_report_request?.phase;
    if (phase === "queued" || phase === "running") busy.add(agent.id);
  }
  return [...busy];
}

export function projectCanArchive(
  projectId: ProjectId,
  liveSends = liveProjectSends(projectId),
): boolean {
  return (
    liveSends.size === 0 &&
    archiveAgentWork(projectId).length === 0 &&
    activeArchiveWorkflowId(projectId) === undefined
  );
}

type LiveProjectSendPair = {
  key: string;
  projectId: ProjectId;
  sendId: SendId;
  agentId: AgentId;
};

/// Whether any project this window has loaded is not idle, by
/// [`projectIsIdle`]. Set by the activity observer on each of its passes, so
/// reading it adds no scan of its own.
export const anyProjectBusy = $state<{ value: boolean }>({ value: false });

let previousLiveProjectSendPairs: LiveProjectSendPair[] = [];
let previousNonIdleProjectIds: ProjectId[] = [];
let activationSeq = 0;

/// The projects the observer evaluates: the union of loaded rosters and projects
/// with workflow runs, matching the two maps [`projectIsIdle`] itself reads.
function allCandidateProjectIds(): ProjectId[] {
  return [...new Set([...Object.keys(agentsByProject), ...Object.keys(workflowRuns)])];
}

/// One pass producing both of the observer's inputs, because both derive from
/// the same per-project live-send map and `buildLiveSendsMap` walks the full
/// transcript of every streaming agent — computing it twice doubles the cost of
/// the app's hottest reactive path (the effect re-runs on every streamed chunk).
///
/// The idle judgment is **delegated to [`projectIsIdle`]**, never re-expressed
/// here. Inlining the workflow clause to save the call would put a second copy
/// of the rule inside the very function that exists to unify it.
function projectActivitySnapshot(): { pairs: LiveProjectSendPair[]; nonIdle: ProjectId[] } {
  const pairs: LiveProjectSendPair[] = [];
  const nonIdle: ProjectId[] = [];
  const candidates = allCandidateProjectIds();
  for (const projectId of candidates) {
    const sends = liveProjectSends(projectId);
    for (const [sendId, agentIds] of sends) {
      for (const agentId of agentIds) {
        pairs.push({ key: `${projectId}:${sendId}:${agentId}`, projectId, sendId, agentId });
      }
    }
    if (!projectIsIdle(projectId, sends)) nonIdle.push(projectId);
  }
  return { pairs, nonIdle };
}

async function afterNextPaint(): Promise<void> {
  await tick();
  if (typeof requestAnimationFrame !== "function") {
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    return;
  }
  await new Promise<void>((resolve) => {
    requestAnimationFrame(() => {
      setTimeout(resolve, 0);
    });
  });
}

/// The reading-mode **fallback**, for a project that goes idle with nothing the
/// completion tracker knows about — e.g. turns observed after a webview reload,
/// which were never registered. Without it, reading mode on such a project would
/// never turn itself off, because the flush that owns clearing never runs.
///
/// **Deliberately edge-triggered, unlike the level-checked flush**, and the
/// difference is not an inconsistency to be tidied away. The flush asks "is
/// everything settled yet?", which becomes true when the last piece of
/// information arrives. This asks "did something I wasn't tracking just finish?",
/// which is an event. A level-checked version would see "idle and nothing
/// tracked" the instant reading mode is enabled on a quiet project and clear it
/// immediately — a click that visibly does nothing.
///
/// **Both guards are required.** `isFlushing` is what stops this branch
/// recreating the suppression race the flush's ordering exists to prevent: when
/// the last outcome settles, the flush starts and awaits `notify`, and this edge
/// then fires on the next effect run with the accumulator already drained.
/// Gating on emptiness alone would make correctness depend on whether the flush
/// clears its state before or after that await; the marker makes it
/// order-independent. Neither guard is redundant.
function clearReadingModeForUntrackedWork(wentIdle: ProjectId[]): void {
  for (const projectId of wentIdle) {
    if (!isReadingMode(projectId)) continue;
    if (hasTrackedActivity(projectId) || isFlushing(projectId)) continue;
    clearReadingMode(projectId);
  }
}

/// Watches two *different* transitions, deliberately kept apart:
///
///  - **Per-send-pair disappearance** → stamps `last_activity` locally, so a
///    project that is still busy elsewhere still sorts as recently active.
///  - **Whole-project not-idle → idle** ([`projectIsIdle`]) → marks the project
///    background-completed for the sidebar checkmark, and — unfiltered by which
///    project is active — drives the reading-mode fallback above.
///
/// Collapsing them would be wrong in both directions: the first must fire while
/// the project is still busy, the second only when everything has stopped.
///
/// **Edge-triggered, and deliberately so** — do not harmonize this with the
/// level-checked completion-notification flush. This answers "did this project
/// just finish while you weren't looking", which is inherently an event, and it
/// never inspects per-turn outcomes, so the late-settlement hazard that forces
/// the notification flush to be level-checked does not apply here.
export function startProjectActivityObserver(
  getNow: () => string = currentIsoTimestamp,
): () => void {
  return $effect.root(() => {
    $effect(() => {
      const { pairs: nowLivePairs, nonIdle: nowNonIdle } = projectActivitySnapshot();
      const completed: ProjectId[] = [];
      const backgroundCompleted: ProjectId[] = [];
      for (const pair of previousLiveProjectSendPairs) {
        if (nowLivePairs.some((nowPair) => nowPair.key === pair.key)) continue;
        if (!completed.includes(pair.projectId)) completed.push(pair.projectId);
      }
      const wentIdle: ProjectId[] = [];
      for (const id of previousNonIdleProjectIds) {
        if (nowNonIdle.includes(id)) continue;
        wentIdle.push(id);
        if (id !== selection.activeProjectId) backgroundCompleted.push(id);
      }
      const candidates = allCandidateProjectIds();
      previousLiveProjectSendPairs = nowLivePairs;
      previousNonIdleProjectIds = nowNonIdle;
      untrack(() => {
        anyProjectBusy.value = nowNonIdle.length > 0;
        if (completed.length > 0) recordProjectsActivityLocally(completed, getNow());
        for (const id of backgroundCompleted) backgroundCompletedProjectIds[id] = true;
        // The completion tracker's second trigger. Pushed rather than pulled: that
        // module is a leaf and must not read workspace state (see its module doc),
        // so the idle judgment it needs is delivered here. Sent on every
        // evaluation, not only on transitions, because its flush is level-checked.
        noteProjectStates(
          candidates.map((projectId) => ({
            projectId,
            projectName: projects.list.find((p) => p.id === projectId)?.name ?? "",
            busy: nowNonIdle.includes(projectId),
          })),
        );
        clearReadingModeForUntrackedWork(wentIdle);
      });
    });
  });
}

/// Fetch the eager registry: the flat project list plus the persistability
/// signal. Called at startup and after any create/delete that changes the
/// registry.
export function loadWorkspace(): Promise<void> {
  if (readInFlight !== null) {
    readRequested = true;
    return readInFlight;
  }
  const generation = loaderGeneration;
  const token = {};
  const worker: Promise<void> = (async () => {
    try {
      let invalidations = 0;
      for (;;) {
        readRequested = false;
        const epoch = mutationEpoch;
        const hostEpoch = hostRegistryEpoch;
        const [status, projectList] = await Promise.all([
          api.workspaceStatus(),
          api.listProjects(),
        ]);
        // A test reset happened underneath: this worker belongs to a previous
        // world and must neither apply nor retry into the next one.
        if (generation !== loaderGeneration) return;
        if (hostEpoch !== hostRegistryEpoch) continue;
        if (epoch !== mutationEpoch) {
          invalidations += 1;
          if (invalidations >= REGISTRY_READ_ATTEMPTS) {
            throw new Error("the project list kept changing while it was being read");
          }
          continue;
        }
        // **No `await` from here to the end of this iteration.** A caller that
        // arrives during a read sets `readRequested` and shares this promise;
        // the decision to read once more, the apply, and (in `finally`) the
        // release of `readInFlight` must be one synchronous step, or a caller
        // could land after the decision to stop and resolve against a list
        // older than its own request with nothing scheduled to fix it.
        workspace.persistable = status.persistable;
        reconcileArchiveErrors(projectList);
        projects.list = applyActivityOverrides(projectList);
        reconcileArchivedActivity(projects.list);
        if (!readRequested) return;
      }
    } finally {
      if (readToken === token) {
        readInFlight = null;
        readToken = null;
      }
    }
  })();
  readInFlight = worker;
  readToken = token;
  return worker;
}

/// Reads of the registry are single-flight: one worker at a time, and a caller
/// that arrives mid-read shares it and is guaranteed one more read *after* its
/// call, so every caller resolves only once a list at least as new as its own
/// request has been applied (or the read failed — a failure rejects every
/// waiter, since none of them got their list). Host notifications and archive
/// replies invalidate old snapshots without spending the retry budget for
/// local row edits.
let readInFlight: Promise<void> | null = null;
/// Identifies the worker that owns `readInFlight`, so a worker finishing late
/// (after a reset replaced it) releases only its own slot.
let readToken: object | null = null;
let readRequested = false;
let mutationEpoch = 0;
let hostRegistryEpoch = 0;
/// Bumped by `_testing.reset()` so a worker from a previous test abandons
/// instead of retrying against the next test's mocks.
let loaderGeneration = 0;
const REGISTRY_READ_ATTEMPTS = 3;

/// Record a local mutation to a registry row, so a read in flight is re-read
/// rather than applied over the newer local state.
function markRegistryMutated(): void {
  mutationEpoch += 1;
}

function refreshAfterHostChange(): Promise<void> {
  hostRegistryEpoch += 1;
  return loadWorkspace();
}

/// Create a project in `directory`, refresh the registry, and activate it.
export async function createProjectAndActivate(name: string, directory: string): Promise<void> {
  const summary = await api.createProject(name, directory);
  await loadWorkspace();
  // Activation must complete first: `create_agent` targets the backend's active
  // project, and `activateProject` issues `set_active_project`. It also clears
  // `agentCreationFailures`, so the seeding below starts from a clean slate.
  const activation = await activateProject(summary.id);
  if (activation !== "activated") return;
  await seedAgentsForInstalledHarnesses(summary.id);
}

/// Auto-populate a freshly created project with one agent per installed harness
/// that opts into auto-seeding (`AUTO_SEED_ON_NEW_PROJECT`); excluded harnesses
/// stay dialog-only. New projects only — called solely from
/// `createProjectAndActivate`, never on activation of an existing project.
///
/// Awaits a *settled* availability probe before reading `installed()`. Two races
/// converge here: the store's startup probe is fired un-awaited and reports `[]`
/// until it resolves, and the PATH those probes search is itself resolved
/// asynchronously — a probe answered from the interim PATH can miss a CLI
/// entirely. Seeding is one-shot, so either race silently produces a project
/// with fewer agents than the user has CLIs, permanently.
///
/// Mirrors the canonical create path (`createAgent` → `registerAgent` →
/// `addAgentToProjectRoster`) per agent — a plain roster re-fetch would skip
/// `registerAgent` and leave the agents without live transcript/dispatch state.
/// Each create is independent: one failure is recorded in `agentCreationFailures`
/// (surfaced as a dismissible banner) and never aborts the rest or the open.
///
/// **Targets a captured project, not live active state.** Both `create_agent`
/// (backend active project) binds to whatever is active *at call time*. If the
/// user navigated to another project mid-seed, continuing could create agents
/// in the wrong project — so we capture the id up front and bail if it changes.
/// Frontend roster insertion uses the returned agent's authoritative project id.
/// The new-project dialog also stays non-dismissible while this runs (belt).
/// The durable backend fix is `create_agent`/`attach_agent` taking an explicit
/// `project_id` instead of reading active state — out of scope here, but the
/// same coupling affects project remove/rename.
async function seedAgentsForInstalledHarnesses(projectId: ProjectId): Promise<void> {
  if (selection.activeProjectId !== projectId) return;
  await loadPreferences();
  if (selection.activeProjectId !== projectId) return;
  // A `capturing` result means the wait expired with the PATH still unresolved,
  // so `installed()` may be short. Seeding proceeds anyway — a wedged
  // non-dismissible dialog is worse than a missing agent — but the user is told.
  if ((await settledHarnessAvailability()) === "capturing") {
    seedPathUnresolved.value = selection.activeProjectId === projectId;
  }
  for (const harness of harnessAvailability.installed()) {
    if (selection.activeProjectId !== projectId) break;
    // Every harness is auto-seeded today, so this guard takes no branch; it is
    // retained as the extension point for a harness that shouldn't be born into
    // a fresh project (see the note above `SUPPORTS_MODEL_SELECTION` in
    // `harnessDisplay.ts`). Such a harness stays selectable in the create-agent
    // dialog — it is just not seeded automatically.
    if (!AUTO_SEED_ON_NEW_PROJECT[harness]) continue;
    try {
      // Claude Code and Codex use the harness default when no configured effort fits.
      const defaults = preferences.agent_defaults[harness];
      const resolved = selectionForNewAgent(defaults, harness);
      if (!resolved.ok) throw new Error(resolved.reason);
      const agentSelection: AgentSelection = resolved.selection;
      const agent = await api.createAgent(
        defaultAgentNameForSelection(harness, agentSelection),
        harness,
        agentSelection,
      );
      if (selection.activeProjectId !== projectId) break;
      await registerAgent(agent);
      if (selection.activeProjectId !== projectId) break;
      addAgentToProjectRoster(agent);
    } catch (err) {
      // Don't strand a banner on a project the user already left.
      if (selection.activeProjectId !== projectId) break;
      agentCreationFailures.push({
        harness,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }
}

/// Removals the backend reported as failed although the agent is gone: the
/// record went, then saving failed, so the agent may come back after a crash.
/// The agent's card is gone with it, so the warning is shown app-wide until
/// dismissed.
export const agentRemovalWarnings = $state<{ agentId: AgentId; name: string; message: string }[]>(
  [],
);

/// Dismiss one removal warning.
export function dismissAgentRemovalWarning(agentId: AgentId): void {
  const index = agentRemovalWarnings.findIndex((warning) => warning.agentId === agentId);
  if (index !== -1) agentRemovalWarnings.splice(index, 1);
}

/// Remove an agent everywhere. The backend tears down its actor (cancelling any
/// in-flight turn), drops its registry record, and deletes Switchboard's
/// per-agent sidecars; on success we drop it from whichever project roster holds
/// it and unregister its live per-agent state (event listener, transcript,
/// runtime). The agent is located across all rosters rather than assumed to be
/// in the active project, mirroring the backend's agent-id → own-project
/// resolution. A dangling recipient preselect needs no cleanup — `ComposeBar`
/// filters its selection against the live roster.
///
/// A failure re-reads the agent's roster before deciding what it meant: saving
/// can fail after the record is already gone. Still listed, the error
/// propagates to the caller (the menu surfaces it and keeps the agent). Gone,
/// the re-read has already dropped it, the error becomes an app-wide warning in
/// [`agentRemovalWarnings`], and the removal resolves, because the agent was
/// removed. A re-read that fails propagates the original error.
export async function removeAgent(agentId: AgentId): Promise<void> {
  // Taken before any await: the roster can change meanwhile.
  const owner = Object.entries(agentsByProject).find(([, agents]) =>
    agents.some((a) => a.id === agentId),
  );
  const name = owner?.[1].find((a) => a.id === agentId)?.name;
  try {
    await api.removeAgent(agentId);
  } catch (err) {
    if (owner === undefined || name === undefined) throw err;
    const [projectId] = owner;
    try {
      await refreshProjectRoster(projectId);
    } catch (refreshErr) {
      console.warn("[switchboard] roster refresh after a failed removal failed", {
        project_id: projectId,
        error: refreshErr,
      });
      throw err;
    }
    if ((agentsByProject[projectId] ?? []).some((a) => a.id === agentId)) throw err;
    agentRemovalWarnings.push({
      agentId,
      name,
      message: err instanceof Error ? err.message : String(err),
    });
    return;
  }
  for (const [projectId, agents] of Object.entries(agentsByProject)) {
    if (agents.some((a) => a.id === agentId)) {
      markRosterChanged(projectId);
      agentsByProject[projectId] = agents.filter((a) => a.id !== agentId);
    }
  }
  unregisterAgents([agentId]);
  forksLoadedWithProject.delete(agentId);
}

/// Rename an agent. The backend re-validates format + uniqueness (the frontend
/// pre-check is UX only) and returns the updated record, which replaces the old
/// one in whichever project roster holds it — located across all rosters rather
/// than assumed to be active, mirroring the backend's agent-id → own-project
/// resolution and matching `removeAgent`. The agent's live per-agent state
/// (`transcripts` / `runtimes`) is keyed by id and carries no name, so nothing
/// else needs updating. Errors propagate to the caller (the inline editor
/// surfaces them and stays in edit mode).
export async function renameAgent(agentId: AgentId, newName: string): Promise<void> {
  const updated = await api.renameAgent(agentId, newName);
  markRosterChanged(updated.project_id);
  replaceAgentRecord(agentId, updated);
}

/// Save the parts of an agent's selection the user changed. Only those parts
/// are sent, so a model or effort change another client made a moment
/// earlier survives the user's change to the other setting.
export async function setAgentSelection(
  agentId: AgentId,
  changes: AgentSelectionChanges,
): Promise<void> {
  const updated = await api.setAgentSelection(agentId, changes);
  markRosterChanged(updated.project_id);
  replaceAgentRecord(agentId, updated);
}

/// One reorder per project in-flight at a time. A concurrent call (e.g. from
/// key autorepeat while a write is still pending) is dropped; the accepted call
/// keeps the previous-state snapshot clean so a failure rollback always restores
/// a backend-consistent order. Dropping is correct here: the last accepted move
/// is the intended order, and the dropped tick just means the animation runs
/// slightly slower than the key repeat rate — imperceptible.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const reorderInFlight = new Set<ProjectId>();

/// Reorder a project's roster. Roster order is the canonical display order
/// everywhere it appears (sidebar cards, compose chips and their ⌘1..9
/// numbering, pane columns and member chips), so the new order is applied
/// optimistically for immediate feedback across all of them, then reconciled
/// with the backend-persisted records. On failure the previous order is
/// restored and the error propagates to the caller (the sidebar surfaces it).
/// Concurrent calls for the same project are dropped (see `reorderInFlight`).
export async function reorderAgents(projectId: ProjectId, orderedIds: AgentId[]): Promise<void> {
  if (reorderInFlight.has(projectId)) return;
  const previous = agentsByProject[projectId];
  if (!previous) return;
  reorderInFlight.add(projectId);
  // Transient lookup, never stored or observed — reactivity not needed.
  // eslint-disable-next-line svelte/prefer-svelte-reactivity
  const byId = new Map(previous.map((a) => [a.id, a]));
  // Mirror the backend's permutation check (take-and-remove: a duplicate id
  // misses on its second lookup), so an exact permutation is the only input
  // that repaints the roster — anything else skips the optimistic update and
  // goes straight to the backend's authoritative rejection, with no transient
  // duplicate cards rendered in between.
  const optimistic: AgentRecord[] = [];
  for (const id of orderedIds) {
    const record = byId.get(id);
    if (record === undefined) break;
    byId.delete(id);
    optimistic.push(record);
  }
  if (optimistic.length === previous.length && orderedIds.length === previous.length) {
    markRosterChanged(projectId);
    agentsByProject[projectId] = optimistic;
  }
  try {
    const reordered = await api.reorderAgents(projectId, orderedIds);
    markRosterChanged(projectId);
    agentsByProject[projectId] = reordered;
  } catch (e) {
    markRosterChanged(projectId);
    agentsByProject[projectId] = previous;
    throw e;
  } finally {
    reorderInFlight.delete(projectId);
    // Either write above replaces the whole list with one taken before or
    // during the reorder, so an agent another client added meanwhile may be
    // missing from it. Read the roster back.
    if (loadStarted.has(projectId)) {
      void refreshProjectRoster(projectId).catch((err: unknown) => {
        console.warn("[switchboard] roster refresh after reorder failed", {
          project_id: projectId,
          error: err,
        });
      });
    }
  }
}

/// Replace an agent's record across whichever project roster holds it — located
/// across all rosters rather than assumed active, matching `renameAgent`.
function replaceAgentRecord(agentId: AgentId, updated: AgentRecord): void {
  for (const [projectId, agents] of Object.entries(agentsByProject)) {
    if (agents.some((a) => a.id === agentId)) {
      agentsByProject[projectId] = agents.map((a) => (a.id === agentId ? updated : a));
    }
  }
}

/// Rename a project. The backend re-validates format + per-directory uniqueness
/// (the frontend pre-check is UX only) and returns the updated listing, which
/// replaces the matching row in `projects.list` in place. The name renders
/// everywhere from `projects.list` (sidebar row + breadcrumb derive from it), so
/// no other state needs touching. Rename doesn't change `last_activity`, so the
/// list order is preserved. Errors propagate to the caller (the inline editor
/// surfaces them and stays in edit mode).
export async function renameProject(projectId: ProjectId, newName: string): Promise<void> {
  const updated = await api.renameProject(projectId, newName);
  markRegistryMutated();
  projects.list = projects.list.map((p) => (p.id === projectId ? { ...p, name: updated.name } : p));
}

/// Permanently delete one project's Switchboard state. The backend drains its
/// agents and removes its on-disk state (never the working directory or harness
/// session files); on success we perform the matching **frontend lifecycle
/// teardown** for that single project and remove its persisted layout
/// preferences. Reversible directory removal keeps those preferences, but a
/// permanently deleted project id must start clean if it is ever reused. Errors
/// propagate to the caller (the menu's inline confirm surfaces them and keeps
/// the row).
export function deleteProject(projectId: ProjectId): Promise<void> {
  const existing = projectDeletionPromises.get(projectId);
  if (existing !== undefined) return existing;

  delete projectDeletions.errors[projectId];
  projectDeletions.pending[projectId] = true;
  const operation = deleteProjectOnce(projectId)
    .catch((error: unknown) => {
      projectDeletions.errors[projectId] = error instanceof Error ? error.message : String(error);
      throw error;
    })
    .finally(() => {
      projectDeletionPromises.delete(projectId);
      delete projectDeletions.pending[projectId];
    });
  projectDeletionPromises.set(projectId, operation);
  return operation;
}

async function deleteProjectOnce(projectId: ProjectId): Promise<void> {
  // Snapshot the agent ids before the await — the roster is dropped below.
  const removedAgentIds = (agentsByProject[projectId] ?? []).map((a) => a.id);

  await api.deleteProject(projectId);
  deletedProjects.add(projectId);

  layout.removeProjectPreferences(projectId);
  // The completion tracker goes *first*: run after `unregisterAgents`, its
  // teardown-settled outcomes could classify and flush a notification for a
  // project that is being deleted.
  forgetProjects([projectId]);
  forgetReadingMode([projectId]);
  unregisterAgents(removedAgentIds);
  unsubscribeProjectWorkflows([projectId]);
  markRegistryMutated();
  projects.list = projects.list.filter((p) => p.id !== projectId);
  forgetArchivedActivity(projectId);
  delete projectArchiveUpdates[projectId];
  delete agentsByProject[projectId];
  delete conversations[projectId];
  delete backgroundCompletedProjectIds[projectId];
  delete projectActivityOverrides[projectId];
  loadStarted.delete(projectId);
  hydrationStarted.delete(projectId);
  sessionFingerprintBaseline.delete(projectId);
  refreshInFlight.delete(projectId);
  previousLiveProjectSendPairs = previousLiveProjectSendPairs.filter(
    (pair) => pair.projectId !== projectId,
  );
  previousNonIdleProjectIds = previousNonIdleProjectIds.filter((id) => id !== projectId);
  if (selection.activeProjectId === projectId) {
    selection.activeProjectId = null;
    selection.activationFailure = null;
    selection.loadingProjectId = null;
  }
}

export const projectArchiveUpdates = $state<
  Record<ProjectId, { pending: boolean; error?: string }>
>({});

export function dismissProjectArchiveError(projectId: ProjectId): void {
  if (projectArchiveUpdates[projectId]?.error !== undefined)
    delete projectArchiveUpdates[projectId];
}

function sameArchiveState(
  left: ProjectListing | undefined,
  right: ProjectListing | undefined,
): boolean {
  return (
    left?.archived === right?.archived &&
    (left?.archive_revision ?? 0) === (right?.archive_revision ?? 0)
  );
}

function reconcileArchiveErrors(list: ProjectListing[]): void {
  for (const id of Object.keys(projectArchiveUpdates)) {
    const before = projects.list.find((project) => project.id === id);
    const after = list.find((project) => project.id === id);
    if (after === undefined || !sameArchiveState(before, after)) dismissProjectArchiveError(id);
  }
}

export async function setProjectArchived(projectId: ProjectId, archived: boolean): Promise<void> {
  if (projectArchiveUpdates[projectId]?.pending) return;
  const before = projects.list.find((project) => project.id === projectId);
  projectArchiveUpdates[projectId] = { pending: true };
  const update = projectArchiveUpdates[projectId];
  try {
    try {
      await api.setProjectArchived(projectId, archived);
    } catch (error) {
      const current = projects.list.find((project) => project.id === projectId);
      if (
        projectArchiveUpdates[projectId] === update &&
        current !== undefined &&
        sameArchiveState(before, current)
      ) {
        projectArchiveUpdates[projectId] = {
          pending: false,
          error: error instanceof Error ? error.message : String(error),
        };
      }
      throw error;
    }
    try {
      await refreshAfterHostChange();
    } catch {
      void loadWorkspace().catch(() => undefined);
    }
  } finally {
    if (projectArchiveUpdates[projectId] === update) delete projectArchiveUpdates[projectId];
  }
}

/// Coalesces registry re-reads that arrive together: a window focus and a
/// visibility change (macOS raises both when the app is brought forward), or the
/// several dispatch failures one agent shutdown emits.
let registryRefresh: Promise<void> | null = null;

/// Re-read the registry because something suggests the list on screen is stale.
/// A directory's availability is computed when the list is read and nothing
/// watches the filesystem, so a folder deleted or moved while the user was
/// elsewhere stays "available" here until something re-lists. Two things
/// suggest staleness: the user returning to the window (they just did something
/// elsewhere), and a send failing before its turn starts (one cause is the
/// working directory being gone). Read failures are swallowed: the list on
/// screen stays, and the next trigger tries again.
export function refreshProjectRegistry(): Promise<void> {
  if (registryRefresh !== null) return registryRefresh;
  const refresh: Promise<void> = loadWorkspace()
    .catch(() => undefined)
    .finally(() => {
      if (registryRefresh === refresh) registryRefresh = null;
    });
  registryRefresh = refresh;
  return refresh;
}

/// Directory repairs in flight and their failures, keyed by project. Shared by
/// every surface that offers the repair, so one pending flag and one error text
/// exist per project wherever it was started from.
export const projectRelocations = $state<{
  pending: Record<ProjectId, true>;
  errors: Record<ProjectId, string>;
}>({ pending: {}, errors: {} });

export function dismissProjectRelocationError(projectId: ProjectId): void {
  delete projectRelocations.errors[projectId];
}

/// Point one project at a new working directory — the repair for a folder that
/// moved or was recreated elsewhere. A sibling project that recorded the same
/// old folder is untouched and repaired on its own.
///
/// The backend drains the project's agents and reloads it against the new path.
/// Nothing loaded here is torn down: per-agent event channels are keyed by agent
/// id and survive the reload, and the conversation on screen is unchanged by a
/// move.
///
/// **The registry is re-read whatever the command returned.** The backend can
/// report an error after the index write is already visible (written, parent
/// directory not yet synced), and it deliberately does so rather than hide an
/// unconfirmed write. Re-listing on the error path is what keeps the row honest
/// in that case: it shows the new path, the unavailable banner clears on its
/// own, and the reported error stands beside it. A re-list failure is reported
/// only when the command itself succeeded, so it never replaces the command's
/// own message. Failures land in `projectRelocations.errors`; nothing throws.
export async function setProjectDirectory(projectId: ProjectId, newPath: string): Promise<void> {
  if (projectId in projectRelocations.pending) return;
  projectRelocations.pending[projectId] = true;
  delete projectRelocations.errors[projectId];
  let failure: unknown;
  try {
    await api.setProjectDirectory(projectId, newPath);
  } catch (err) {
    failure = err;
  }
  try {
    await refreshProjectRegistry();
  } catch (err) {
    if (failure === undefined) failure = err;
  }
  delete projectRelocations.pending[projectId];
  if (failure !== undefined) {
    projectRelocations.errors[projectId] =
      failure instanceof Error ? failure.message : String(failure);
    return;
  }
  // A project that could not open at all (its folder was unreadable at open
  // time) is left on the activation error until something retries. The repair
  // is what that error was waiting for, so re-open without asking for a Retry.
  if (selection.activeProjectId === projectId && selection.activationFailure !== null) {
    void activateProject(projectId);
  }
}

/// Wire the pre-turn-failure hook that drives [`refreshProjectRegistry`]. Called
/// once at app start; returns the uninstall, which clears only this hook.
export function installRegistryStalenessRefresh(): () => void {
  return setDispatchFailedHook(() => void refreshProjectRegistry());
}

/// Dismiss the auto-create failure banner for one harness.
export function dismissAgentCreationFailure(harness: HarnessKind): void {
  const idx = agentCreationFailures.findIndex((f) => f.harness === harness);
  if (idx !== -1) agentCreationFailures.splice(idx, 1);
}

/// Display the given project. The switch is immediate (responsive); the backend
/// work happens behind it. Loads the roster + hydrates the conversation on
/// first activation (once), then issues `set_active_project` — but only after
/// open/list/register succeed, so the backend's active project never points at
/// one that failed to load. On failure, records `activationFailure` (the center
/// pane shows a retry affordance instead of an endless loading state); the
/// error is cleared here on every (re)activation, so switching away or retrying
/// clears a stale failure.
export async function activateProject(projectId: ProjectId): Promise<ActivationResult> {
  const seq = ++activationSeq;
  selection.activeProjectId = projectId;
  selection.activationFailure = null;
  selection.loadingProjectId = projectId;
  delete backgroundCompletedProjectIds[projectId];
  // Auto-create failures pertain to a just-created project; switching away (or
  // re-activating) clears the banner. `createProjectAndActivate` seeds *after*
  // this, so its failures survive.
  agentCreationFailures.length = 0;
  seedPathUnresolved.value = false;
  // A re-activation is a switch back to a project whose load already ran — the
  // only time a staleness refresh applies (first activation hydrates fresh).
  const isReactivation = loadStarted.has(projectId);
  await afterNextPaint();
  if (seq !== activationSeq || selection.activeProjectId !== projectId) return "superseded";
  try {
    await ensureProjectLoaded(projectId);
    if (seq !== activationSeq || selection.activeProjectId !== projectId) return "superseded";
    await api.setActiveProject(projectId);
    if (seq !== activationSeq || selection.activeProjectId !== projectId) return "superseded";
    selection.loadingProjectId = null;
    // Pick up TUI-continued turns on switch-back. Inside the `seq` guard so a
    // superseded activation can't kick off a refresh for a project the user has
    // already navigated away from. Awaited so the refreshed turns are applied
    // before the activation resolves (tests and callers can rely on it).
    if (isReactivation) {
      await maybeRefreshProject(projectId);
      if (seq !== activationSeq || selection.activeProjectId !== projectId) return "superseded";
    }
    return "activated";
  } catch (err) {
    if (seq !== activationSeq || selection.activeProjectId !== projectId) return "superseded";
    selection.activationFailure =
      err instanceof api.ActivationFailureError
        ? { type: err.type, message: err.message }
        : { type: "other", message: err instanceof Error ? err.message : String(err) };
    selection.loadingProjectId = null;
    return "failed";
  }
}

/// The error a load or refresh ends with when its project was deleted while it
/// waited: a sync that meets it answers failed with the real reason.
function projectRemoved(): Error {
  return new Error("the project was removed while the window was loading it");
}

/// Open a project in the window: roster, agent subscriptions, workflow
/// channel, first history read. Runs for a project the user selects, and in
/// the background for one another client is about to start a turn in.
///
/// **A project deleted during any of its waits is not brought back.** Deleting
/// drops the load from `loadStarted`, so after each wait the load checks it is
/// still the project's own, and otherwise undoes what it set up and fails
/// rather than re-create the roster, listeners, and history of a project that
/// no longer exists.
function ensureProjectLoaded(projectId: ProjectId): Promise<void> {
  const existing = loadStarted.get(projectId);
  if (existing !== undefined) return existing;
  deletedProjects.delete(projectId);
  // Held in an object the body can read, to compare against its own promise.
  const own: { load?: Promise<void> } = {};
  const removed = (): boolean => loadStarted.get(projectId) !== own.load;
  own.load = (async () => {
    await api.openProject(projectId);
    if (removed()) throw projectRemoved();
    // **Before the roster, and awaited.** Reclaiming orphaned staged attachments
    // is only safe while no agent of this project can hold queued work, because a
    // queued send's attachment is referenced by neither the journal (written at
    // turn-start) nor the compose draft (cleared at send). Registering the agents
    // is what makes them targetable, so this is the last moment that holds — and
    // it has to be awaited, not fired off, or the registration below races it.
    await api.reclaimProjectAttachments(projectId, draftAttachmentPaths(projectId));
    if (removed()) throw projectRemoved();
    const agents = await api.listAgents(projectId);
    if (removed()) throw projectRemoved();
    agentsByProject[projectId] = agents;
    await Promise.all(agents.map((a) => registerAgent(a)));
    if (removed()) {
      unregisterAgents(agents.map((a) => a.id));
      delete agentsByProject[projectId];
      throw projectRemoved();
    }
    // Subscribe to the project's workflow progress channel (not active-gated, so
    // a run in a background project keeps updating). Idempotent; seeds run state.
    void subscribeProjectWorkflows(projectId);
    // Queued like every later read, so one that starts after it (an attached
    // agent's history, say) waits for it and then sees what it missed, instead
    // of running alongside it and racing to replace the overlay. The chain then
    // holds every read that is running or queued, which is also what lets the
    // sync for another client's turn wait for the first load
    // (`syncProjectForTurn`). Awaiting a second `hydrateProject` would not: it
    // returns "skipped" at once.
    void chainProjectLoad(projectId, () => hydrateProject(projectId));
  })();
  const load = own.load;
  loadStarted.set(projectId, load);
  // Allow a retry if the load (open/lock/roster) failed — a transient failure
  // shouldn't permanently wedge the project as un-activatable.
  load.catch(() => {
    if (loadStarted.get(projectId) === load) loadStarted.delete(projectId);
  });
  return load;
}

/// Hydrate a project's conversation: split the merged backend shape into the
/// per-project overlay (user messages + outcome markers) and per-agent
/// hydration (agent-turn content regrouped by `agent_id` and fed through the
/// existing per-agent hydrate path). Per-agent `load_error` marks just that
/// agent's hydration failed; the rest of the project still renders. Idempotent
/// + sticky via `hydrationStarted`.
///
/// **`agentTurnFilter`** scopes which agents' *agent turns* are (re-)applied —
/// supplied only on a staleness **refresh** (`maybeRefreshProject`), set to the
/// refresh-capable agents. The whole project is re-read (the journal-join that
/// classifies imported-vs-journaled user content needs all agents), but agent
/// turns are merged only for refresh-capable agents: a non-refresh-capable agent
/// that ran a turn in Switchboard this session already advanced its own file,
/// and its live turn's key is `None`, so re-merging its disk copy would
/// *duplicate* the live turn (the live-vs-disk hazard the per-harness gate
/// exists to prevent). On first hydrate the filter is absent → all agents apply
/// (safe: no live turns exist at project open).
/// Outcome of a hydration attempt, for callers that must distinguish "the data
/// arrived" from "nothing changed".
///
/// **`skipped` and `failed` are not interchangeable, and neither is `applied`.**
/// A refresh deliberately preserves the previously loaded conversation when it
/// fails (see below), so `conversations[projectId].status` reads `"complete"`
/// whether the read succeeded or threw — it cannot be used as a success signal
/// by anyone downstream. `skipped` means another hydration held the guard, so
/// this caller's work may still be pending and should be retried later.
export type HydrateOutcome = "applied" | "skipped" | "failed";

export async function hydrateProject(
  projectId: ProjectId,
  agentTurnFilter?: ReadonlySet<AgentId>,
  onRefreshFailure?: (message: string) => void,
): Promise<HydrateOutcome> {
  if (hydrationStarted.has(projectId)) return "skipped";
  hydrationStarted.add(projectId);
  // A read of a deleted project writes nothing, whether it started before the
  // deletion or was queued behind another read: it would put back the
  // conversation and the agents' transcripts of a project that is gone.
  const deleted = (): boolean => deletedProjects.has(projectId);
  if (deleted()) return "failed";
  // A refresh (the only caller passing `agentTurnFilter`) re-reads over a
  // known-good loaded view, so it must be non-destructive: keep the current
  // conversation displayed while re-reading, and on failure leave it (and the
  // baseline) untouched — a best-effort switch-back refresh must never turn a
  // working view into a blank/error one for a transient hiccup. First
  // hydration/retry still show the loading state and surface failures.
  const isRefresh = agentTurnFilter !== undefined;
  if (!isRefresh) conversations[projectId] = { items: [], status: "loading" };
  // Capture the freshness baseline BEFORE the parse, best-effort: a file written
  // between this stat and the parse leaves the baseline behind the parsed state,
  // so the next refresh re-reads (a benign deduped no-op) rather than missing the
  // change. A failed fingerprint fetch just means no refresh baseline (full
  // reload still works) — it must not fail the hydration.
  let baseline: AgentSessionFingerprint[] | undefined;
  try {
    baseline = await api.projectSessionFingerprints(projectId);
  } catch (e) {
    console.warn("[switchboard] projectSessionFingerprints failed", {
      project_id: projectId,
      error: e,
    });
  }
  try {
    const convo = await api.loadProjectConversation(projectId);
    if (deleted()) return "failed";

    // Sends represented live in the slices this session own their rendering
    // there; drop the journal's copy of them from the overlay to avoid a doubled
    // user/outcome row. No-op on first hydrate; load-bearing on refresh.
    const liveSends = liveSliceSendIds(projectId);

    const overlay: ConversationItem[] = [];
    // Function-local computation scratch — recreated each call, never observed
    // reactively (the reactive sinks are `conversations` and the per-agent
    // `transcripts`/`runtimes`), so a plain Map/Set is correct here.
    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const turnsByAgent = new Map<AgentId, LoadedTurn[]>();
    for (const item of convo.items) {
      if (item.kind === "agent_turn") {
        const arr = turnsByAgent.get(item.agent_id) ?? [];
        arr.push({
          role: "agent",
          turn_id: item.turn_id,
          agent_id: item.agent_id,
          send_id: item.send_id ?? null,
          send_correlation: item.send_correlation ?? null,
          started_at: item.started_at,
          ended_at: item.ended_at ?? null,
          status: item.status,
          items: item.items,
          usage: item.usage ?? null,
          // Thread per-turn model/effort through this hand-built remap so the
          // footer's model survives restart — a field not copied here is silently
          // dropped (which is exactly how it went missing before).
          model: item.model ?? null,
          effort: item.effort ?? null,
          spend: item.spend ?? null,
          // Thread the stable hydration key through this hand-built remap — the
          // merge dedups on it, and a field not copied here is silently dropped.
          hydration_key: item.hydration_key ?? null,
          // Likewise the compaction-continuation link — the merge uses it to
          // collapse a continuation into the live resident that spans it.
          continuation_of: item.continuation_of ?? null,
        });
        turnsByAgent.set(item.agent_id, arr);
      } else if (item.kind === "system_marker") {
        // An agent-scoped inter-turn marker (compaction). It has no send and no
        // live counterpart (compaction is reopen-only), so it never needs the
        // live-slice dedup below — pass it straight through to the overlay.
        overlay.push(item);
      } else {
        // user_message | outcome — the project-level overlay. Skip a journaled
        // row (has a `send_id`) whose send is already live in a slice; imported
        // prompts (`send_id` null) have no live counterpart and pass through.
        if (item.send_id != null && liveSends.has(item.send_id)) continue;
        overlay.push(item);
      }
    }

    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const metaByAgent = new Map(convo.agents.map((m) => [m.agent_id, m]));
    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const agentIds = new Set<AgentId>([
      ...turnsByAgent.keys(),
      ...convo.agents.map((a) => a.agent_id),
    ]);
    for (const agentId of agentIds) {
      // On refresh, leave non-refresh-capable agents' content frozen (see the
      // doc above) — their slice and prior state are untouched.
      if (agentTurnFilter !== undefined && !agentTurnFilter.has(agentId)) continue;
      const meta = metaByAgent.get(agentId);
      if (meta?.load_error != null) {
        // This agent's transcript failed to load — record the error (surfaced
        // in the sidebar, distinct from a failed turn) but keep the rest of the
        // project rendering.
        const rt = runtimes[agentId];
        if (rt !== undefined) {
          runtimes[agentId] = {
            ...rt,
            hydration_status: "failed",
            hydration_error: meta.load_error,
          };
        }
        continue;
      }
      // Spread rather than a hand-listed mapping: this call site dropped the
      // inventory's capture time by omitting it from such a list, and a list
      // here would have to be updated for every field the backend adds. The
      // extra `AgentConversationMeta` keys (`agent_id`, `warnings`,
      // `load_error`) ride along inert — the builder reads only the fields it
      // declares, and supplies the authoritative agent id itself.
      applyAgentHydrate(agentId, {
        turns: turnsByAgent.get(agentId) ?? [],
        ...meta,
      });
    }

    conversations[projectId] = { items: overlay, status: "complete" };
    // `!= null`: the probe is best-effort, and its failure can read as an
    // explicit null as well as absence (see `seedPendingForkHistory`).
    if (baseline != null) recordFingerprintBaseline(projectId, baseline, agentTurnFilter);
    if (!isRefresh) seedPendingForkHistory(projectId, baseline);
    // A per-agent parse failure means that agent contributed no turns even
    // though the project load succeeded — for a caller waiting on one specific
    // agent's history that is a failure, not an application.
    const filtered = agentTurnFilter;
    if (filtered !== undefined) {
      const failedAgent = convo.agents.some(
        (meta) => filtered.has(meta.agent_id) && meta.load_error != null,
      );
      if (failedAgent) return "failed";
    }
    return "applied";
  } catch (e) {
    const message = e instanceof Error ? e.message : String(e);
    console.warn("[switchboard] hydrateProject failed", { project_id: projectId, error: e });
    if (deleted()) return "failed";
    // A failed refresh keeps the prior loaded conversation (and its baseline)
    // intact — log only, so the next switch-back retries. A failed first
    // hydration/retry surfaces the error (there is no good view to protect).
    if (!isRefresh) {
      conversations[projectId] = { items: [], status: "failed", error: message };
    } else {
      // A caller that has somewhere better to show the reason than the log.
      onRefreshFailure?.(message);
    }
    return "failed";
  }
}

/// Save the fingerprints a read captured as the baseline the next staleness
/// check compares against.
///
/// **A filtered read records only the agents it merged.** It captured every
/// agent's fingerprint, but applied turns only for the agents in the filter. Saving
/// the rest would mark another agent's newer file as seen without its new turns
/// shown: a Claude session continued in a terminal, followed by any fork, would
/// then never be reread on switch-back. Their old entries stay, so the next check
/// still finds them changed.
function recordFingerprintBaseline(
  projectId: ProjectId,
  captured: AgentSessionFingerprint[],
  agentTurnFilter: ReadonlySet<AgentId> | undefined,
): void {
  if (agentTurnFilter === undefined) {
    sessionFingerprintBaseline.set(projectId, captured);
    return;
  }
  // Function-local scratch, never observed reactively.
  // eslint-disable-next-line svelte/prefer-svelte-reactivity
  const merged = new Map(
    (sessionFingerprintBaseline.get(projectId) ?? []).map((entry) => [entry.agent_id, entry]),
  );
  for (const entry of captured) {
    if (agentTurnFilter.has(entry.agent_id)) merged.set(entry.agent_id, entry);
  }
  sessionFingerprintBaseline.set(projectId, [...merged.values()]);
}

/// On re-activation of an already-loaded project, re-read its conversation if a
/// **refresh-capable** agent's session file changed since last hydration (the
/// user continued it in the harness's own TUI). The cheap `stat`-only fingerprint
/// check gates the expensive parse: when nothing changed, `loadProjectConversation`
/// is never called. The re-read merges agent turns only for refresh-capable
/// agents and is dup-safe via the stable key (see `hydrateProject`). A failed
/// fingerprint check degrades to "no refresh" (the displayed history just isn't
/// updated until the next switch).
async function maybeRefreshProject(projectId: ProjectId): Promise<void> {
  const baseline = sessionFingerprintBaseline.get(projectId);
  if (baseline === undefined) return; // not yet hydrated → nothing to refresh
  if (refreshInFlight.has(projectId)) {
    // Run again when the current one finishes — see `refreshRequestedAgain`.
    refreshRequestedAgain.add(projectId);
    return;
  }
  refreshInFlight.add(projectId);
  try {
    let current: AgentSessionFingerprint[];
    try {
      current = await api.projectSessionFingerprints(projectId);
    } catch (e) {
      console.warn("[switchboard] refresh freshness check failed", {
        project_id: projectId,
        error: e,
      });
      return;
    }
    const baseByAgent = new Map(baseline.map((f) => [f.agent_id, f]));
    // eslint-disable-next-line svelte/prefer-svelte-reactivity
    const refreshCapable = new Set<AgentId>();
    let anyStale = false;
    for (const f of current) {
      if (!f.refresh_capable) continue;
      refreshCapable.add(f.agent_id);
      if (fingerprintChanged(baseByAgent.get(f.agent_id)?.fingerprint, f.fingerprint)) {
        anyStale = true;
      }
    }
    // Unchanged → do NOT re-read (the parse path stays uncalled).
    if (!anyStale) return;
    // Behind any fork-history read already queued, and ahead of the next one —
    // otherwise an older read finishing last would replace the overlay this one
    // is about to build.
    await chainProjectLoad(projectId, async () => {
      hydrationStarted.delete(projectId);
      return await hydrateProject(projectId, refreshCapable);
    });
  } finally {
    refreshInFlight.delete(projectId);
    // Exactly one follow-up, not a loop: the flag is cleared before the re-run,
    // so requests arriving during *that* run queue one more and no further. A
    // steady stream of requests therefore costs one extra read, never an
    // unbounded chain.
    if (refreshRequestedAgain.delete(projectId)) {
      await maybeRefreshProject(projectId);
    }
  }
}

/// Re-attempt a project's conversation hydration after an outright load
/// failure. Clears the sticky `hydrationStarted` guard so `hydrateProject`
/// re-runs (the `loadStarted` open/roster guard is untouched — open succeeded;
/// only the conversation merge failed). A failed load applied nothing, so the
/// re-attempt cannot duplicate content.
///
/// **Never while a reply could be written during the read.** It rereads every
/// agent, and a Codex reply still being written can't be matched to its saved
/// copy, so it would show twice. So it refuses while any agent is working
/// ([`projectHistoryRetryBlock`]), and the project counts as loading from the
/// click rather than from when the read starts: the read may wait behind
/// another one, and the compose bar holds sends while a project's history is
/// loading, so no reply can start in that wait either.
export async function retryProjectHydration(projectId: ProjectId): Promise<void> {
  // Re-entrancy guard. `hydrateProject` feeds each agent's turns through the
  // per-agent append-merge (`applyAgentHydrate`), so two concurrent project
  // retries would duplicate every turn without a stable key — not only the
  // `conversations` overlay (which is last-write-wins and would be fine).
  const before = conversations[projectId];
  if (before?.status === "loading") return;
  if (projectHistoryRetryBlock(projectId) !== null) return;
  conversations[projectId] = { items: before?.items ?? [], status: "loading" };
  try {
    // Chained like every other read, so "every read of a project is queued
    // behind the others" holds by construction rather than by each caller
    // remembering. The guard above catches a read
    // that is already *running*; it cannot see one merely queued, and two
    // overlapping reads race to replace the whole overlay.
    await chainProjectLoad(projectId, async () => {
      hydrationStarted.delete(projectId);
      return await hydrateProject(projectId);
    });
  } finally {
    // `hydrateProject` always settles the status. A read that ended any other
    // way must not leave the project loading, which would hold every send.
    if (conversations[projectId]?.status === "loading") {
      conversations[projectId] = before ?? { items: [], status: "failed" };
    }
  }
}

/// Why a project's history can't be retried right now, or `null` when it can:
/// the project-wide Retry, shown when the whole project's history failed to
/// load. It rereads every agent, so it waits until none has a reply running or
/// queued, for the reason [`historyRetryBlock`] gives for one agent.
export function projectHistoryRetryBlock(projectId: ProjectId): string | null {
  const working = (agentsByProject[projectId] ?? []).some((agent) =>
    agentIsWorking(runtimes[agent.id]),
  );
  if (!working) return null;
  return "Retry is available once every agent in this project has finished replying, including any queued messages.";
}

/// Append a freshly created/attached agent to its owning project's roster so
/// an async completion cannot place it in whichever project is active later.
/// An agent already there is replaced in place: a roster refresh for another
/// client's change can land between the window's own create and this call.
export function addAgentToProjectRoster(agent: AgentRecord): void {
  markRosterChanged(agent.project_id);
  placeInRoster(agent);
}

function placeInRoster(agent: AgentRecord): void {
  const existing = agentsByProject[agent.project_id] ?? [];
  agentsByProject[agent.project_id] = existing.some((a) => a.id === agent.id)
    ? existing.map((a) => (a.id === agent.id ? agent : a))
    : [...existing, agent];
}

/// Projects deleted this session, so a history read that was waiting or queued
/// when its project was deleted can tell, and write nothing. A project opened
/// again (its id restored to the store) leaves the set.
// Bookkeeping only — never read during render.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const deletedProjects = new Set<ProjectId>();

/// Counts the window's own changes to each project's roster: create, attach,
/// fork, remove, rename, selection save, reorder. Bumped by those actions
/// only, never by a roster refresh applying what it read, so overlapping
/// refreshes cannot invalidate each other.
// Bookkeeping only — never read during render.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const rosterChanges = new Map<ProjectId, number>();

function markRosterChanged(projectId: ProjectId): void {
  rosterChanges.set(projectId, (rosterChanges.get(projectId) ?? 0) + 1);
}

/// The roster read in flight per project, and whether a caller arrived during
/// it and so needs one more read after it.
// Bookkeeping only — never read during render.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const rosterReads = new Map<ProjectId, { done: Promise<void>; again: boolean }>();

const ROSTER_READ_ATTEMPTS = 3;

/// Re-read a loaded project's roster and fold in what another client changed:
/// a new agent is registered and added (its card and compose chip appear), a
/// renamed or reconfigured one is replaced in place, and a removed one is
/// dropped with its live state.
///
/// **A read older than the user's own change is never applied.** It would
/// put the old state back: a removed agent's card, a reverted name, a model
/// the editor then compares against. So a read during which the window
/// changed the roster is discarded and repeated, the shape the project-list
/// read (`loadWorkspace`) has. Reads are one at a time per project, and a
/// caller arriving during one shares it and gets one more read after it, so
/// every caller resolves with a roster at least as new as its request. After
/// `ROSTER_READ_ATTEMPTS` discarded reads it fails: a sync then answers
/// failed and the backend sends nothing, rather than proceed on a roster it
/// could not read.
///
/// Registration comes first, as on every create path, so an agent is never on
/// screen without its event subscription; the read is checked again after it,
/// since the user can change the roster or delete the project meanwhile.
function refreshProjectRoster(projectId: ProjectId): Promise<void> {
  const inFlight = rosterReads.get(projectId);
  if (inFlight !== undefined) {
    inFlight.again = true;
    return inFlight.done;
  }
  const read: { done: Promise<void>; again: boolean } = {
    done: Promise.resolve(),
    again: false,
  };
  read.done = (async () => {
    try {
      let discarded = 0;
      for (;;) {
        read.again = false;
        const before = rosterChanges.get(projectId) ?? 0;
        const fetched = await api.listAgents(projectId);
        const fresh = (): boolean =>
          loadStarted.has(projectId) && (rosterChanges.get(projectId) ?? 0) === before;
        let added: AgentRecord[] = [];
        if (fresh()) {
          const shown = agentsByProject[projectId] ?? [];
          added = fetched.filter((agent) => !shown.some((a) => a.id === agent.id));
          await Promise.all(added.map((agent) => registerAgent(agent)));
        }
        // **No `await` from here to the end of the iteration**, so the check,
        // the apply, and the decision to stop are one step no caller lands in.
        if (!loadStarted.has(projectId)) {
          unregisterAgents(added.map((agent) => agent.id));
          throw projectRemoved();
        }
        if (!fresh()) {
          // Give up only what this read registered and nothing now shows.
          const shown = agentsByProject[projectId] ?? [];
          unregisterAgents(
            added.filter((agent) => !shown.some((a) => a.id === agent.id)).map((a) => a.id),
          );
          discarded += 1;
          if (discarded >= ROSTER_READ_ATTEMPTS) {
            throw new Error("the project's agents kept changing while they were being read");
          }
          continue;
        }
        const removed = (agentsByProject[projectId] ?? [])
          .filter((shown) => !fetched.some((agent) => agent.id === shown.id))
          .map((agent) => agent.id);
        if (removed.length > 0) dropRemovedAgents(projectId, removed);
        for (const agent of fetched) {
          const known = (agentsByProject[projectId] ?? []).find((a) => a.id === agent.id);
          if (known === undefined) {
            placeInRoster(agent);
          } else if (JSON.stringify(known) !== JSON.stringify(agent)) {
            replaceAgentRecord(agent.id, agent);
          }
        }
        if (!read.again) return;
      }
    } finally {
      if (rosterReads.get(projectId) === read) rosterReads.delete(projectId);
    }
  })();
  rosterReads.set(projectId, read);
  return read.done;
}

/// Drop agents another client removed: out of the roster, their live state
/// torn down, and their card state forgotten, as the window's own remove does.
function dropRemovedAgents(projectId: ProjectId, agentIds: AgentId[]): void {
  agentsByProject[projectId] = (agentsByProject[projectId] ?? []).filter(
    (agent) => !agentIds.includes(agent.id),
  );
  unregisterAgents(agentIds);
  for (const agentId of agentIds) {
    forksLoadedWithProject.delete(agentId);
    layout.removeAgentCardState(projectId, agentId);
  }
}

/// Resolve once no read of the project is running or queued, including reads
/// queued while waiting.
async function settleProjectLoads(projectId: ProjectId): Promise<void> {
  for (
    let tail = projectLoadChain.get(projectId);
    tail !== undefined;
    tail = projectLoadChain.get(projectId)
  ) {
    await tail.catch(() => undefined);
  }
}

/// Get a project ready for a turn another client (an orchestrator over MCP)
/// is about to start in it, and report the agents the window is listening to.
/// Never changes the selection: the user keeps looking at what they were.
///
/// Ready means nothing is in flight that the turn would race: the project is
/// open with its roster current, every agent's subscription has settled, the
/// workflow channel is live, and no history read is running or queued. The
/// first history load assumes no turn is running while it reads, and Tauri
/// does not replay events, so the turn has to wait for all of it. A history
/// load that failed still counts as settled — nothing is in flight, so the
/// turn is safe — and the window shows that error as it would anyway. An
/// open or roster read that fails is reported, and the backend sends nothing.
///
/// A turn that is a fork's first carries the fork: once the roster is
/// current, so the fork is in it and the pane layout was reconciled against
/// the whole roster, the fork is placed as the window's own forks are and its
/// earlier conversation is queued for reading, which the settle below waits
/// for ([`placeCarriedFork`]).
export async function syncProjectForTurn(
  projectId: ProjectId,
  fork?: DesktopSyncFork,
): Promise<DesktopSyncAck> {
  // Whether this request is what opens the project: its first load then
  // starts after the fork exists and reads the fork's conversation too.
  const opensProject = !loadStarted.has(projectId);
  try {
    await ensureProjectLoaded(projectId);
    // After the request arrived, never from before it: every agent the
    // backend could send to then exists in this read, and the window reports
    // exactly the agents it hears, so a newer one is refused, not missed.
    await refreshProjectRoster(projectId);
  } catch (err) {
    return { status: "failed", message: err instanceof Error ? err.message : String(err) };
  }
  // The project can be deleted during any wait here, after the re-read
  // succeeded too; nothing is set up for it then, and the answer says why.
  const removed: DesktopSyncAck = { status: "failed", message: projectRemoved().message };
  // Idempotent: settles any registration in flight and retries one that
  // failed, which gives an unreachable agent another chance on every sync.
  await Promise.all((agentsByProject[projectId] ?? []).map((agent) => registerAgent(agent)));
  if (!loadStarted.has(projectId)) return removed;
  if (fork !== undefined) void placeCarriedFork(projectId, fork, opensProject);
  try {
    await subscribeProjectWorkflows(projectId);
  } catch (err) {
    // A send does not depend on the workflow channel; a run started without
    // it still runs, and its state is read again when the project reloads.
    console.warn("[switchboard] workflow subscription failed during sync", {
      project_id: projectId,
      error: err,
    });
  }
  await settleProjectLoads(projectId);
  if (!loadStarted.has(projectId)) return removed;
  return {
    status: "ready",
    listening_agents: (agentsByProject[projectId] ?? [])
      .filter((agent) => isListening(agent.id))
      .map((agent) => agent.id),
  };
}

/// Place a fork another client created, carried by the readiness request for
/// its first turn, as the window's own Fork places one
/// ([`registerForkInOwnPane`] without the create): its own visible pane, or
/// a new one, never its source's, and no other agent moves. Not revealed:
/// revealing is the user's own fork's justification (an explicit action with
/// an immediate result), and background work never changes what the user is
/// looking at, so a new pane may start minimized. Then its earlier
/// conversation: a Codex fork's is read now, through the project's read
/// chain the sync settles before answering, unless the fork has work running
/// or queued, in which case the idle hook reads it, because a reread must
/// not overlap a reply being written to its file; a Claude fork's arrives
/// with its first reply, so its cue is armed.
///
/// Idempotent by fork identity, because a retry carries the fork again and a
/// timed-out request's handler keeps running: placement is skipped only when
/// the fork already sits in a pane without its source. A plain roster refresh
/// can have dropped it beside its source, showing every inherited message
/// twice, and "already in a pane" would wrongly skip that case. The check
/// runs right before the move, with no await between them, since two
/// handlers can be here at once. Works on the fork's current record from the
/// roster just refreshed, never a creation-time one, so a retry cannot revert
/// a rename, and a fork removed between attempts is not restored.
///
/// **No second read when the request opened the project.** The backend
/// creates the fork before it asks, so a first load this request started
/// read the roster with the fork in it and, for a Codex fork, followed its
/// pointer to its earlier conversation, as the load after a restart does.
/// Reading again would read the whole project twice before answering, on a
/// large project past the backend's deadline. Such a fork is remembered in
/// [`forksLoadedWithProject`], so a retry or an overlapping handler does not
/// read either, and it is not an eager fork: a failed load of its history
/// shows Retry, as after a restart, with no automatic retry. A load that was
/// already running or done before the request may predate the fork, so the
/// read stays.
function placeCarriedFork(
  projectId: ProjectId,
  carried: DesktopSyncFork,
  opensProject: boolean,
): Promise<void> | undefined {
  const roster = agentsByProject[projectId] ?? [];
  const fork = roster.find((a) => a.id === carried.fork_id);
  if (fork === undefined) return;
  const rosterIds = roster.map((a) => a.id);
  const pane = paneOfAgent(projectId, rosterIds, fork.id);
  if (pane === null || pane.members.includes(carried.source_agent_id)) {
    const placed =
      pane === null && assignAgentToFirstVisibleEmptyPane(projectId, rosterIds, fork.id) !== null;
    if (!placed) {
      const paneId = createEmptyPane(projectId, rosterIds);
      moveAgentToPane(projectId, rosterIds, fork.id, paneId);
    }
  }
  if (supportsForkWithoutTurn(fork.harness)) {
    if (opensProject) forksLoadedWithProject.add(fork.id);
    if (forksLoadedWithProject.has(fork.id)) return;
    eagerForks.add(fork.id);
    if (!agentIsWorking(runtimes[fork.id])) return loadForkInheritedHistory(fork.id);
  } else if (!forkHistoryLoaded.has(fork.id)) {
    forkHistoryPending.add(fork.id);
  }
}

/// Codex forks another client created whose earlier conversation came in
/// with the project's own first load, which a readiness request carrying the
/// fork started (`placeCarriedFork`), so no read of their own is queued.
// Bookkeeping only — never read during render.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const forksLoadedWithProject = new Set<AgentId>();

/// Another client changed a project's roster. A loaded project re-reads it so
/// the change shows without a reload; a project not loaded reads it when it
/// loads.
function onRosterChanged(projectId: ProjectId): void {
  const load = loadStarted.get(projectId);
  if (load === undefined) return;
  void load
    .then(() => refreshProjectRoster(projectId))
    .catch((err: unknown) => {
      console.warn("[switchboard] roster refresh failed", { project_id: projectId, error: err });
    });
}

/// Another client dismissed one of a loaded project's workflow runs, so the
/// window stops showing it as blocking.
function onRunsChanged(projectId: ProjectId): void {
  if (loadStarted.has(projectId)) void refreshRuns(projectId);
}

/// Listen for what the backend tells the window about other clients: the
/// request to get a project ready for a turn, and the changes that start no
/// turn. Called once at app start; resolves to the uninstall.
export async function installDesktopSync(): Promise<() => void> {
  const unlisteners = await Promise.all([
    api.listenDesktopSyncProject(answerSyncRequest),
    api.listenDesktopRosterChanged(onRosterChanged),
    api.listenProjectsChanged(() => void refreshAfterHostChange().catch(() => undefined)),
    api.listenDesktopRunsChanged(onRunsChanged),
  ]);
  // Requests emitted before the listener existed (the window's first seconds,
  // or a reload) were lost as events; the backend still holds them.
  try {
    for (const request of await api.desktopPendingSyncs()) answerSyncRequest(request);
  } catch (err) {
    console.warn("[switchboard] could not fetch waiting sync requests", err);
  }
  return () => {
    for (const unlisten of unlisteners) unlisten();
  };
}

/// Requests being answered, so one delivered both as an event and by the
/// waiting-requests fetch is answered once.
// Bookkeeping only — never read during render.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const syncsInFlight = new Set<string>();

type LocalForkSubmit = {
  projectId: ProjectId;
  sourceId: AgentId;
  onReady: (fork: AgentRecord) => void;
  readyFork?: AgentId;
};

// Only the acknowledgement and invoke continuations use these callbacks.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const localForkSubmits = new Map<SendId, LocalForkSubmit>();

export async function submitLocalFork(
  target: api.ProjectSubmission,
  sourceId: AgentId,
  sendId: SendId,
  text: string,
  attachments: Parameters<typeof api.forkAndSend>[4],
  onReady: (fork: AgentRecord) => void,
): ReturnType<typeof api.forkAndSend> {
  localForkSubmits.set(sendId, { projectId: target.projectId, sourceId, onReady });
  try {
    return await api.forkAndSend(target, sourceId, sendId, text, attachments);
  } finally {
    localForkSubmits.delete(sendId);
  }
}

function confirmLocalFork(request: DesktopSyncRequest, result: DesktopSyncAck): DesktopSyncAck {
  const carried = request.fork;
  const sendId = carried?.local_send_id;
  if (carried === undefined || sendId === undefined || result.status !== "ready") return result;
  const submit = localForkSubmits.get(sendId);
  const roster = agentsByProject[request.project_id] ?? [];
  const fork = roster.find((agent) => agent.id === carried.fork_id);
  if (
    submit?.projectId !== request.project_id ||
    submit.sourceId !== carried.source_agent_id ||
    fork === undefined ||
    fork.project_id !== submit.projectId ||
    !result.listening_agents.includes(fork.id) ||
    (submit.readyFork !== undefined && submit.readyFork !== fork.id)
  ) {
    return {
      status: "failed",
      message: "Switchboard could not connect the fork to its pending send.",
    };
  }
  const ids = roster.map((agent) => agent.id);
  const pane = paneOfAgent(request.project_id, ids, fork.id);
  if (pane === null)
    return { status: "failed", message: "Switchboard could not place the new fork." };
  if (submit.readyFork === undefined) {
    revealPane(request.project_id, ids, pane.id);
    submit.onReady(fork);
    submit.readyFork = fork.id;
  }
  return {
    status: "local_fork_ready",
    project_id: request.project_id,
    fork_id: fork.id,
    send_id: sendId,
    listening_agents: result.listening_agents,
  };
}

function answerSyncRequest(request: DesktopSyncRequest): void {
  if (syncsInFlight.has(request.request_id)) return;
  syncsInFlight.add(request.request_id);
  void syncProjectForTurn(request.project_id, request.fork)
    .then((result) =>
      api.desktopProjectSynced(request.request_id, confirmLocalFork(request, result)),
    )
    .catch((err: unknown) => {
      console.warn("[switchboard] project sync acknowledgement failed", {
        project_id: request.project_id,
        error: err,
      });
    })
    .finally(() => syncsInFlight.delete(request.request_id));
}

/// Fork a Codex agent and send nothing: the agent card's Fork item.
///
/// Returns as soon as the fork exists, without waiting for its earlier
/// conversation. That read rereads the whole project and can queue behind
/// another, and the caller holds the project's compose claim until this
/// returns, only to cover the original's lock during creation. The fork is
/// marked as loading its history until the read settles instead, so only
/// sends to the fork wait for it.
///
/// Refused for a harness that can't fork without a turn: a Claude branch
/// registered with no message would never come into existence.
export async function forkAgentWithoutSending(sourceId: AgentId): Promise<AgentRecord> {
  const source = agentRecordById(sourceId);
  if (source === undefined || !supportsForkWithoutTurn(source.harness)) {
    throw new Error("Only a Codex agent can be forked without sending a message.");
  }
  const fork = await registerForkInOwnPane(sourceId);
  eagerForks.add(fork.id);
  void loadForkInheritedHistory(fork.id);
  return fork;
}

/// Register a branch from the agent card and give it its own visible pane.
///
/// Ordering is load-bearing and mirrors the create/attach path:
/// `registerAgent` first (it initializes the runtime *before* subscribing, so an
/// event arriving immediately after the command resolves finds somewhere to
/// land), then roster, then placement.
///
/// **Placement:** the branch gets its own visible pane. Never the parent's
/// pane — they share history with identical timestamps, so co-paning renders
/// every inherited message twice. Prefer a visible empty pane the user already
/// has; otherwise create one. **No other agent moves.** Creating the pane from
/// the unified view keeps every agent the view showed in the first pane: unlike
/// the header's "+", a fork isn't a layout gesture, so it never hides
/// conversations the user was looking at. A new pane may start *minimized* when
/// the row is full — hence `revealPane`, which also handles focus mode by
/// making the branch the maximized pane rather than dropping the user out of
/// focus. A fork is an explicit action with an immediate result, and a branch
/// in a pane the user cannot see reads as "my fork vanished." The parent is
/// left exactly where it is.
async function registerForkInOwnPane(sourceId: AgentId): Promise<AgentRecord> {
  const fork = await api.forkAgent(sourceId);
  await registerAgent(fork);
  addAgentToProjectRoster(fork);
  const rosterIds = (agentsByProject[fork.project_id] ?? []).map((item) => item.id);
  let paneId = assignAgentToFirstVisibleEmptyPane(fork.project_id, rosterIds, fork.id);
  if (paneId === null) {
    paneId = createEmptyPane(fork.project_id, rosterIds);
    moveAgentToPane(fork.project_id, rosterIds, fork.id, paneId);
  }
  revealPane(fork.project_id, rosterIds, paneId);
  return fork;
}

/// Forks whose inherited history has already been loaded. A Claude fork's
/// branch point only materializes when its first turn runs, so its transcript
/// shows just that turn until the session file is re-read. A Codex fork's is
/// read right after it is created. This mark stops the automatic reload after
/// each turn from repeating a read that worked; an explicit Retry clears it.
///
/// **Exactly one *successful* load per fork**, hence a set of the ones that
/// succeeded rather than a set of the ones attempted.
// Bookkeeping only — never read during render, so it needs no reactivity.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const forkHistoryLoaded = new Set<AgentId>();

/// Forks created **this session** by a harness that forks without a turn
/// (Codex). They carry no `forked_from_session`, which is what marks a lazy
/// fork, so this is how the load right after creation, and its automatic retry
/// once the fork is idle, recognise them. After a restart nothing needs it: the
/// ordinary project load follows the fork's pointer and includes its earlier
/// conversation, and a failure there shows Retry like any agent's.
// Bookkeeping only — never read during render, so it needs no reactivity.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const eagerForks = new Set<AgentId>();

/// Forks materialized **this session** whose inherited history hasn't arrived
/// yet — the transcript's "this is a branch, its earlier conversation is still
/// coming" cue. Reactive because it is read during render.
///
/// **Deliberately not the same set as [`forkHistoryLoaded`].** The two answer
/// different questions. The refresh's one-shot guard tracks whether the history
/// has been pulled; this tracks whether the *user needs telling* that it hasn't.
/// Armed at fork creation, and re-armed on project open for branches that never
/// materialized (see [`seedPendingForkHistory`]) — a branch whose first turn
/// failed before a restart is still waiting, and the cue would otherwise vanish
/// in exactly the case it was widened to cover.
const forkHistoryPending = new SvelteSet<AgentId>();

/// Tail of each project's chain of pending reads. Bookkeeping only — never read
/// during render.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const projectLoadChain = new Map<ProjectId, Promise<unknown>>();

/// Run `load` after every project read already queued, and make it the one the
/// *next* caller waits behind.
///
/// **Every read of a project rebuilds and replaces its whole overlay**, filtered
/// only on the per-agent slices — so two concurrent reads do not merge, the
/// later-finishing one simply wins. An older read landing last reverts the view:
/// a fork-history read in flight across a compaction erases the recap marker
/// that compaction just fetched, until something loads the project again.
///
/// The publish is **synchronous, before awaiting the predecessor** — that is the
/// whole mechanism. Read-then-await-then-publish (what each caller used to do on
/// its own) serializes only against the *first* read: two callers arriving during
/// one load both await it, then both start together. Publishing first means the
/// second sees the first's promise and chains behind it instead.
///
/// The chain is bounded in practice, not by construction: fork-history reads are
/// one-shot per branch, an agent's reread runs once per Retry click or attach
/// and not while one is loading, and the staleness refresh coalesces to one
/// follow-up, so nothing here generates an unbounded queue. A future caller that fires per
/// event would need its own coalescing.
async function chainProjectLoad<T>(projectId: ProjectId, load: () => Promise<T>): Promise<T> {
  const prior = projectLoadChain.get(projectId);
  const next = (async () => {
    if (prior !== undefined) await prior.catch(() => undefined);
    return await load();
  })();
  projectLoadChain.set(projectId, next);
  try {
    return await next;
  } finally {
    // Only if still the tail — a later caller has already taken ownership
    // otherwise, and deleting would let the one after it skip the queue.
    if (projectLoadChain.get(projectId) === next) projectLoadChain.delete(projectId);
  }
}

/// Whether `agentId` is a fork still waiting for its inherited history — read by
/// the transcript to decide whether to explain the branch's empty backlog.
export function isAwaitingForkHistory(agentId: AgentId): boolean {
  return forkHistoryPending.has(agentId);
}

/// Re-arm the branch cue for forks that never materialized, on project open.
///
/// A branch created in an earlier session whose first turn failed has no session
/// file and therefore no inherited history — the cue is exactly as true as it was
/// before the restart, and the next successful turn is what resolves it. A branch
/// that *did* materialize needs no cue: the ordinary load already brought its
/// history in.
///
/// **The signal is the session file, not the transcript.** "Fork provenance plus
/// an empty per-agent slice" looks equivalent and is not: a real session can load
/// with no agent turns (cancelled after the file was created, a parent holding
/// only a dangling prompt), which would pin a permanent "history is coming" cue
/// on a branch that already has everything. The fingerprint distinguishes them —
/// for a refresh-capable harness an absent fingerprint means the file does not
/// exist. When fingerprints are unavailable, seed nothing: a missing cue is
/// cosmetic, a false permanent one is not.
function seedPendingForkHistory(
  projectId: ProjectId,
  fingerprints: AgentSessionFingerprint[] | undefined,
): void {
  // `== null` deliberately: the probe is best-effort and its failure path can
  // yield either absence or an explicit null. Seeding must never be able to
  // break the hydration it rides along with.
  if (fingerprints == null) return;
  const byAgent = new Map(fingerprints.map((f) => [f.agent_id, f]));
  for (const agent of agentsByProject[projectId] ?? []) {
    if (agent.forked_from_session == null) continue;
    if (forkHistoryLoaded.has(agent.id)) continue;
    const fingerprint = byAgent.get(agent.id);
    if (fingerprint === undefined || !fingerprint.refresh_capable) continue;
    if (fingerprint.fingerprint == null) forkHistoryPending.add(agent.id);
  }
}

/// What came of rereading one agent's history: `hydrateProject`'s outcome, or
/// `not_loaded` when the project's own history wasn't loaded by the time the
/// read's turn came, so nothing was read.
type RereadOutcome = HydrateOutcome | "not_loaded";

/// Reread one agent's history through the project read. This is how every
/// one-agent history load runs: Retry, an agent attached to an existing
/// session, and a fork's earlier conversation.
///
/// **The project read, not a per-agent load.** The agent's messages belong in
/// the project's shared list, which this rebuilds whole, so a later project
/// read can't add them a second time. It also keeps the notices the project
/// read produces, such as "this fork's earlier conversation is unavailable".
/// Agent turns are applied for this agent only, and a reply already on screen
/// collapses against its saved copy by `hydration_key`.
///
/// **Waits its turn, then reads only if the project's history has loaded.** A
/// project read already queued (the project's first load, or its Retry) may
/// have started before this agent existed or before its file changed, so this
/// one runs after it rather than beside it. If the project's history isn't
/// loaded by then, nothing is read: a targeted read would mark the project
/// loaded while holding only this agent's turns, and the pending project read,
/// or the project's Retry, rereads every agent anyway.
///
/// A read that throws keeps the view that was loaded and reports why through
/// `onFailure`. A failure to load this one agent is recorded on the agent by
/// `hydrateProject`. `onReadStart` runs once this read's turn has come and it is
/// about to read, after any read queued ahead of it has finished.
async function rereadAgentHistory(
  agent: AgentRecord,
  onFailure: (message: string) => void,
  onReadStart?: () => void,
): Promise<RereadOutcome> {
  const projectId = agent.project_id;
  return await chainProjectLoad(projectId, async () => {
    if (conversations[projectId]?.status !== "complete") return "not_loaded";
    onReadStart?.();
    hydrationStarted.delete(projectId);
    return await hydrateProject(projectId, new Set([agent.id]), onFailure);
  });
}

/// [`rereadAgentHistory`] with the agent shown as loading its history until the
/// read settles: for Retry, an attached agent, and a Codex fork. While it shows
/// loading, sends to it and workflow runs wait, so the read doesn't overlap a
/// reply being written to the agent's session file.
///
/// **Loading from the request until this read ends, including its own read.** A
/// read queued ahead of this one can include the agent and mark it loaded, e.g.
/// the project's first load when an attach finishes before that load reads the
/// agent list. So the mark is set again when this read starts, from the current
/// runtime so what the earlier read filled in stays. Otherwise sends to the
/// agent would resume while this read runs, and a Codex reply caught
/// half-written would show twice.
///
/// **Never leaves it loading.** An applied read marks the agent complete, and a
/// failed one marks it failed with the reason. A read that didn't run puts back
/// what was showing before, rather than leave a spinner nothing will clear. An
/// unexpected error marks it failed, with Retry.
async function rereadAgentHistoryShowingProgress(agentId: AgentId): Promise<RereadOutcome> {
  const agent = agentRecordById(agentId);
  const before = runtimes[agentId];
  if (agent === undefined || before === undefined || before.hydration_status === "loading") {
    return "skipped";
  }
  const markLoading = (): void => {
    const current = runtimes[agentId];
    if (current === undefined || current.hydration_status === "loading") return;
    runtimes[agentId] = { ...current, hydration_status: "loading", hydration_error: undefined };
  };
  markLoading();
  let outcome: RereadOutcome;
  try {
    outcome = await rereadAgentHistory(
      agent,
      (message) => markHistoryFailed(agentId, message),
      markLoading,
    );
  } catch (err) {
    markHistoryFailed(agentId, err instanceof Error ? err.message : String(err));
    return "failed";
  }
  const after = runtimes[agentId];
  if (after?.hydration_status === "loading") {
    runtimes[agentId] = {
      ...after,
      hydration_status: before.hydration_status,
      hydration_error: before.hydration_error,
    };
  }
  return outcome;
}

/// Show an agent's history load as failed, with Retry, unless a more specific
/// failure (a per-agent load error `hydrateProject` recorded) is already showing.
function markHistoryFailed(agentId: AgentId, message: string): void {
  const runtime = runtimes[agentId];
  if (runtime === undefined || runtime.hydration_status === "failed") return;
  runtimes[agentId] = { ...runtime, hydration_status: "failed", hydration_error: message };
}

/// Whether `agent` is a fork whose earlier conversation Switchboard loads after
/// creating it: a Claude branch (marked by its parent session) or a Codex fork
/// created this session.
function isForkAwaitingHistoryLoad(agent: AgentRecord): boolean {
  return agent.forked_from_session != null || eagerForks.has(agent.id);
}

/// Record that a fork's earlier conversation arrived, so the automatic reload
/// stops and the transcript stops saying it is still coming.
function noteForkHistoryLoaded(agentId: AgentId): void {
  forkHistoryLoaded.add(agentId);
  forkHistoryPending.delete(agentId);
}

/// Load a fork's earlier conversation, once it can be read.
///
/// - **A Claude fork** comes into existence during its first reply, so this
///   runs after each completed reply until a read succeeds. The trigger is the
///   outcome, not the file: the frontend can't stat a session file, so "did this
///   turn materialize the branch?" is approximated by `Completed`, and
///   cancelled or failed turns re-arm it (a fork whose first turn was cancelled
///   may still have a complete child file, harness-behavior §3.5). Its file is
///   safe to reread mid-reply, so nothing waits for this read.
/// - **A Codex fork** exists once created, so this runs right after creation,
///   and again once the fork is idle if that failed. It shows the fork as
///   loading meanwhile, so nothing is sent to it during the read.
///
/// Two branches whose first replies land together each get their own read,
/// queued one after the other ([`rereadAgentHistory`]): coalescing them would
/// drop the second branch's history until its next completed reply, which may
/// never come.
async function loadForkInheritedHistory(agentId: AgentId): Promise<void> {
  const agent = agentRecordById(agentId);
  if (agent === undefined || !isForkAwaitingHistoryLoad(agent)) return;
  if (forkHistoryLoaded.has(agentId)) return;
  const outcome = eagerForks.has(agentId)
    ? await rereadAgentHistoryShowingProgress(agentId)
    : await rereadAgentHistory(agent, () => undefined);
  if (outcome === "applied") noteForkHistoryLoaded(agentId);
}

/// Why `agent`'s history can't be retried right now, or `null` when it can.
///
/// **Not until the project's history has loaded.** Retry rereads through the
/// project read, which needs it ([`rereadAgentHistory`]); until then the
/// project's own load, or its Retry, reads this agent too.
///
/// **Not while a reply is running or queued.** A reread then finds the reply
/// half-written in the session file, and a Codex reply gets the id that matches
/// it to its saved copy only once it ends, so the partial copy would show as a
/// second reply until Switchboard restarts. Claude's rereads are safe
/// mid-reply, but one rule is simpler and the wait is at most the agent's
/// current work.
///
/// A finished reply can still lack that id, and a Retry then shows it twice:
/// every Antigravity reply (gap G43), and a Codex reply that ended abnormally
/// (gap G44, both in `docs/harness-behavior.md`). Retry stays available then:
/// refusing it would leave the history missing until a restart, which is worse
/// than one reply shown twice. Only the automatic retry skips such an agent.
export function historyRetryBlock(agent: AgentRecord): string | null {
  if (conversations[agent.project_id]?.status !== "complete") {
    return "Retry is available once the project's history has loaded.";
  }
  if (!agentIsWorking(runtimes[agent.id])) return null;
  return `Retry is available once ${agent.name} has finished replying, including any queued messages.`;
}

/// Retry loading an agent's history after a failure, through the project read
/// like every one-agent history load ([`rereadAgentHistoryShowingProgress`]).
export async function retryAgentHistory(agentId: AgentId): Promise<void> {
  const agent = agentRecordById(agentId);
  // The buttons are disabled meanwhile (`historyRetryBlock`); this covers a
  // click that lands as a reply starts or the project begins reloading.
  if (agent === undefined || historyRetryBlock(agent) !== null) return;
  if (runtimes[agentId]?.hydration_status === "loading") return;
  // An explicit Retry always reads again. The once-per-fork mark only stops
  // the automatic reload after each turn from repeating a read that worked; a
  // fork that loaded once can still fail a later project reload.
  forkHistoryLoaded.delete(agentId);
  const outcome = await rereadAgentHistoryShowingProgress(agentId);
  if (outcome === "applied" && isForkAwaitingHistoryLoad(agent)) noteForkHistoryLoaded(agentId);
}

/// Load the history of an agent just attached to an existing harness session.
///
/// Through the project read, like every one-agent history load: the session's
/// messages belong in the project's shared list, and a project read later on
/// (switching back to the project, a fork) would otherwise add them a second
/// time. If the project's first load is still running, this waits for it,
/// because that read may have started before the agent existed.
export async function loadAttachedAgentHistory(agentId: AgentId): Promise<void> {
  await rereadAgentHistoryShowingProgress(agentId);
}

/// Wire the hooks that drive [`loadForkInheritedHistory`]: after a reply for a
/// Claude fork, and once idle for a Codex fork. Called once at app start; both
/// are no-ops for every non-fork agent.
export function installForkHistoryRefresh(): void {
  setTurnTerminalHook((agentId, outcome, kind) => {
    const projectId = agentRecordById(agentId)?.project_id;
    if (projectId !== undefined) {
      const read = archiveActivityReads.get(projectId);
      if (read !== undefined) void refreshArchivedActivity(projectId, read);
    }
    if (outcome !== "completed") return;
    // A Claude fork materializes during its first reply and its file is safe
    // to reread at once. A Codex fork's retry waits for the idle hook below.
    if (!eagerForks.has(agentId)) void loadForkInheritedHistory(agentId);
    if (kind === "compaction") {
      // The recap the harness wrote lives in its own session file, and the
      // compaction turn itself carries no content — so without this re-read the
      // marker explaining what was summarized only appears after a project
      // switch. `maybeRefreshProject` stays private: this is its second caller,
      // not a reason to export it.
      const agent = agentRecordById(agentId);
      if (agent !== undefined) void maybeRefreshProject(agent.project_id);
    }
  });
  // A Codex fork whose earlier conversation failed to load retries once it has
  // nothing running or queued: retrying when one reply ends would reread the
  // fork's session file while the next queued reply is being written to it.
  // It stops once a load succeeds; a later failure needs Retry. It also skips a
  // fork showing a reply the reread couldn't match to its saved copy, which
  // would then appear twice; the failure stays on screen with Retry instead.
  setAgentIdleHook((agentId) => {
    const projectId = agentRecordById(agentId)?.project_id;
    if (projectId !== undefined) {
      const read = archiveActivityReads.get(projectId);
      if (read !== undefined) void refreshArchivedActivity(projectId, read);
    }
    if (!eagerForks.has(agentId) || forkHistoryLoaded.has(agentId)) return;
    if (agentIsWorking(runtimes[agentId]) || showsUnmatchableReply(agentId)) return;
    void loadForkInheritedHistory(agentId);
  });
}

/// Whether `agentId` shows a reply that a reread of its session file can't
/// match to the reply's saved copy, because it carries no saved-copy id
/// (`hydration_key`). A reread would add that saved copy as a second reply.
/// A Codex reply is left without one when it ends abnormally (Codex exits
/// mid-reply, or its output breaks off or can't be parsed), or when the
/// session file couldn't be read as it ended (`docs/harness-behavior.md`,
/// gap G44).
///
/// Deliberately stricter than needed: a queued message cancelled before it ran,
/// or a send that failed before starting, also leaves an agent row with no id
/// though nothing of it was saved. Telling those apart from a reply that ended
/// before writing anything would mean guessing from the row; the cost is only
/// the automatic retry for that session, and Retry still works.
function showsUnmatchableReply(agentId: AgentId): boolean {
  return (transcripts[agentId] ?? []).some(
    (turn) => turn.role === "agent" && turn.hydration_key == null,
  );
}

/// Test-only reset. Production never calls this; the module is a singleton, so
/// tests reset between runs to avoid bleed.
export const _testing = {
  placeCarriedFork,
  assumeProjectOpen(projectId: ProjectId): void {
    if (!loadStarted.has(projectId)) loadStarted.set(projectId, Promise.resolve());
  },
  reset(): void {
    forkHistoryLoaded.clear();
    forkHistoryPending.clear();
    eagerForks.clear();
    forksLoadedWithProject.clear();
    refreshRequestedAgain.clear();
    projectLoadChain.clear();
    rosterChanges.clear();
    rosterReads.clear();
    deletedProjects.clear();
    syncsInFlight.clear();
    setTurnTerminalHook(undefined);
    setAgentIdleHook(undefined);
    setDispatchFailedHook(undefined);
    loaderGeneration += 1;
    reconcileArchivedActivity([]);
    for (const id of Object.keys(projectArchiveUpdates)) delete projectArchiveUpdates[id];
    readInFlight = null;
    readToken = null;
    readRequested = false;
    registryRefresh = null;
    for (const key of Object.keys(projectRelocations.pending))
      delete projectRelocations.pending[key];
    for (const key of Object.keys(projectRelocations.errors)) delete projectRelocations.errors[key];
    workspace.persistable = true;
    projects.list = [];
    for (const key of Object.keys(projectDeletions.pending)) delete projectDeletions.pending[key];
    for (const key of Object.keys(projectDeletions.errors)) delete projectDeletions.errors[key];
    projectDeletionPromises.clear();
    selection.activeProjectId = null;
    selection.activationFailure = null;
    selection.loadingProjectId = null;
    previousLiveProjectSendPairs = [];
    previousNonIdleProjectIds = [];
    anyProjectBusy.value = false;
    activationSeq = 0;
    loadStarted.clear();
    hydrationStarted.clear();
    sessionFingerprintBaseline.clear();
    refreshInFlight.clear();
    for (const key of Object.keys(agentsByProject)) delete agentsByProject[key];
    for (const key of Object.keys(conversations)) delete conversations[key];
    for (const key of Object.keys(backgroundCompletedProjectIds))
      delete backgroundCompletedProjectIds[key];
    for (const key of Object.keys(projectActivityOverrides)) delete projectActivityOverrides[key];
    agentCreationFailures.length = 0;
    seedPathUnresolved.value = false;
  },
};
