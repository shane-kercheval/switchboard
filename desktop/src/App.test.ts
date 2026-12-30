import { mockGroupedSend, SendResultChannel } from "../tests/desktopSendMock";
import { vi, describe, it, expect, beforeEach, afterEach } from "vitest";
import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { flushSync, tick } from "svelte";
import type {
  AgentRecord,
  AgentSelection,
  MessagePin,
  NormalizedEvent,
  Prompt,
  ProjectConversation,
  ProjectListing,
  ProjectSummary,
  RepoListing,
  Preferences,
  UpdateState,
} from "$lib/types";
import { ALL_HARNESSES } from "$lib/harnessDisplay";
import { DEFAULT_AGENT_SELECTIONS } from "$lib/agentSelection";
import { DEFAULT_COMPACTION_LIMIT } from "$lib/compactionLimit";
import folderChangeAgentEvents from "../tests/fixtures/folder-change-agent-events.json";

// No model agy offers today lacks an effort axis, but the pickers still handle
// one (agy 1.1.19 offered two), so these tests add one to the model table.
vi.mock("$lib/antigravityModels.json", async (importOriginal) =>
  (await import("../tests/fixtures/antigravityModels")).withStandIns(importOriginal),
);
import { shortcut } from "$lib/platform";
// Static import so App.svelte's (large) component-tree transform happens at
// module collection, not inside the first test that calls `mountApp`. `vi.mock`
// is hoisted above all imports, so the mocked IPC/event/dialog modules still
// apply. Importing it lazily charged the cold transform (~8s locally, more on
// CI) to the first test's 15s budget, which intermittently timed it out.
import App from "./App.svelte";

// App.svelte tests focus on the workspace-level orchestration: eager registry
// load, lazy per-project activation (roster + hydration), display-only project
// switching (listeners persist), the not-persistable signal, and the
// post-restart merged-conversation render. Per-screen UI (ProjectsSidebar /
// Sidebar / UnifiedTranscript / ComposeBar) has its own component tests; these
// verify the glue.
//
// The IPC layer is mocked with a small **stateful fake backend** so flows read
// naturally (add directory → create project → activate → send) without
// asserting brittle call orders.

// A *set* of handlers per channel: the real `listen` is multi-subscriber (the
// availability store and the status list both subscribe to
// `harness_path_resolved`), so a single-slot map would let the second
// registration silently displace the first — hiding real behavior and failing
// tests that fire the shared event.
const listenCallbacks = new Map<string, Set<(e: { payload: NormalizedEvent }) => void>>();
function fireTo(channel: string, event: NormalizedEvent): void {
  const cbs = listenCallbacks.get(channel);
  if (cbs === undefined || cbs.size === 0) {
    throw new Error(`no listener registered for ${channel}`);
  }
  for (const cb of cbs) cb({ payload: event });
}
const listenMock = vi.fn(async (event: string, handler: unknown): Promise<() => void> => {
  const cb = handler as (e: { payload: NormalizedEvent }) => void;
  const cbs = listenCallbacks.get(event) ?? new Set();
  cbs.add(cb);
  listenCallbacks.set(event, cbs);
  return () => {
    cbs.delete(cb);
    if (cbs.size === 0) listenCallbacks.delete(event);
  };
});
const openDialogMock = vi.fn(async (_options: unknown): Promise<string | null> => null);

// --- stateful fake backend ---
type Backend = {
  persistable: boolean;
  restoreError: string | null;
  projects: ProjectListing[];
  rosters: Map<string, AgentRecord[]>;
  conversations: Map<string, ProjectConversation>;
  activeProjectId: string | null;
  probeFailures: Set<string>;
  // Harnesses `get_harness_install_status` should report as not-installed
  // (keyed by HarnessKind). Drives the Supported CLIs install-status tests.
  notInstalled: Set<string>;
  // Harnesses whose `create_agent` should reject (keyed by HarnessKind).
  // Drives the partial-auto-create-failure test.
  createAgentFailFor: Set<string>;
  // Which PATH the fake backend claims its install answers came from.
  // `capturing` models a probe answered before the login-shell PATH resolved.
  pathSource: "capturing" | "login_shell" | "fallback";
  // When set, `get_harness_install_status` waits on this gate before
  // resolving — lets a test hold the probe "pending" to exercise the
  // auto-create race guard (await a fresh probe before reading installed()).
  installGate: Promise<void> | null;
  listProjectsGate: Promise<void> | null;
  // When set, `notify` parks on this gate. Lets a test hold a completion
  // notification "in flight" and check that nothing restores the project's
  // visibility to the gate while it is.
  notifyGate: Promise<void> | null;
  // When set, `await_harness_path` waits on this gate — models a PATH capture
  // that settles during seeding. Unset means the wait returns immediately with
  // whatever `pathSource` says, modelling an expired budget.
  awaitPathGate: Promise<void> | null;
  // When set, `create_agent` waits on this gate before resolving — lets a
  // test park the seeding loop after its first create (call is recorded on
  // invoke) to exercise the captured-project-id bail.
  createAgentGate: Promise<void> | null;
  // When set, `open_project` waits on this project's gate before resolving — lets a test
  // observe the immediate UI state while project activation is still pending.
  openProjectGates: Map<string, Promise<void>>;
  deleteProjectGates: Map<string, Promise<void>>;
  agentQueue: AgentRecord[];
  sendMessageId: string;
  loadConvoCalls: string[];
  failOpenFor: Map<string, unknown>;
  failRelocateFor: Map<string, { message: string; applied: boolean }>;
  failDeleteFor: Map<string, string>;
  // When set, `remove_agent` deletes the agent from its roster and then
  // rejects with this message, as a save that failed after the record went.
  failRemoveAfterDeleting: string | null;
  failConvoFor: Set<string>;
  failPickFor: Set<string>;
  // Git-view tracked repos returned by `list_tracked_repos` / `read_tracked_repo`.
  trackedRepos: RepoListing[];
  openEditorFailure: string | null;
  openEditorQueue: Promise<unknown>[];
  prompts: Prompt[];
  pins: Map<string, MessagePin[]>;
  failPinLoadFor: Set<string>;
  failPinSaveFor: Set<string>;
  agentDefaults: Preferences["agent_defaults"];
  preferencesGate: Promise<void> | null;
  updateState: UpdateState;
};
let backend: Backend;
let agentSeq = 0;

function freshBackend(): Backend {
  return {
    persistable: true,
    restoreError: null,
    projects: [],
    rosters: new Map(),
    conversations: new Map(),
    activeProjectId: null,
    probeFailures: new Set(),
    notInstalled: new Set(),
    createAgentFailFor: new Set(),
    pathSource: "login_shell",
    installGate: null,
    listProjectsGate: null,
    notifyGate: null,
    awaitPathGate: null,
    createAgentGate: null,
    openProjectGates: new Map(),
    deleteProjectGates: new Map(),
    agentQueue: [],
    sendMessageId: "77777777-7777-7000-8000-777777777777",
    loadConvoCalls: [],
    failOpenFor: new Map(),
    failRelocateFor: new Map(),
    failDeleteFor: new Map(),
    failRemoveAfterDeleting: null,
    failConvoFor: new Set(),
    failPickFor: new Set(),
    trackedRepos: [],
    openEditorFailure: null,
    openEditorQueue: [],
    prompts: [],
    pins: new Map(),
    failPinLoadFor: new Set(),
    failPinSaveFor: new Set(),
    agentDefaults: structuredClone(DEFAULT_AGENT_SELECTIONS),
    preferencesGate: null,
    updateState: { type: "idle", last_checked: null },
  };
}

const REVIEW_PROMPT: Prompt = {
  provider: "local",
  name: "review",
  title: "Code Review",
  description: "Review code",
  arguments: [{ name: "focus", description: "What to focus on", required: true }],
  tags: [],
};

function summaryFor(id: string): ProjectSummary {
  const row = backend.projects.find((p) => p.id === id);
  if (row === undefined) throw new Error(`open of unknown project ${id}`);
  return { id: row.id, name: row.name, created_at: row.created_at };
}

const invokeMock = vi.fn(async (cmd: string, args?: Record<string, unknown>): Promise<unknown> => {
  switch (cmd) {
    case "set_project_directory": {
      // Mirrors the real command: the project's row moves, and the next list
      // read reports the new folder as available.
      const projectId = args?.projectId as string;
      const newPath = args?.newPath as string;
      const failure = backend.failRelocateFor.get(projectId);
      const row = backend.projects.find((p) => p.id === projectId);
      if (row === undefined) throw new Error(`relocate of unknown project ${projectId}`);
      if (failure?.applied !== true) {
        if (failure !== undefined) throw new Error(failure.message);
      }
      row.directory = newPath;
      row.directory_available = true;
      backend.failOpenFor.delete(projectId);
      // The backend's uncertain commit: the write landed, but its durability
      // could not be confirmed, so it errors *after* the row moved.
      if (failure?.applied === true) throw new Error(failure.message);
      return null;
    }
    case "workspace_status":
      return { persistable: backend.persistable };
    case "list_projects":
      if (backend.listProjectsGate !== null) await backend.listProjectsGate;
      return backend.projects;
    case "archived_project_activity":
      return { busy_agents: [], run_id: null };
    case "set_project_archived":
      if (backend.restoreError !== null) throw new Error(backend.restoreError);
      backend.projects = backend.projects.map((row) =>
        row.id === args?.projectId
          ? {
              ...row,
              archived: args.archived === true,
              archive_revision: (row.archive_revision ?? 0) + 1,
            }
          : row,
      );
      return null;
    case "pick_directory": {
      // Read-only probe: lists the projects the store holds for the chosen
      // folder. Mirrors the real `pick_directory_impl` the new-project form
      // calls for duplicate-name validation.
      const path = args?.path as string;
      if (backend.failPickFor.has(path)) throw new Error("incompatible .switchboard/ version");
      const found = backend.projects.filter((p) => p.directory === path);
      return {
        path,
        has_switchboard: found.length > 0,
        projects: found.map((p) => ({ id: p.id, name: p.name, created_at: p.created_at })),
      };
    }
    case "delete_project": {
      const projectId = args?.projectId as string;
      const gate = backend.deleteProjectGates.get(projectId);
      if (gate !== undefined) await gate;
      const deleteError = backend.failDeleteFor.get(projectId);
      if (deleteError !== undefined) throw new Error(deleteError);
      backend.projects = backend.projects.filter((project) => project.id !== projectId);
      backend.rosters.delete(projectId);
      backend.conversations.delete(projectId);
      if (backend.activeProjectId === projectId) backend.activeProjectId = null;
      return null;
    }
    case "create_project": {
      const id = `00000000-0000-7000-8000-0000000c${(backend.projects.length + 1)
        .toString()
        .padStart(4, "0")}`;
      const row: ProjectListing = {
        id,
        name: args?.name as string,
        created_at: "2026-05-20T00:00:00Z",
        directory: args?.directory as string,
        directory_available: true,
        last_activity: "2026-05-20T00:00:00Z",
        archived: false,
      };
      backend.projects.push(row);
      backend.rosters.set(id, []);
      return summaryFor(id);
    }
    case "open_project": {
      const pid = args?.projectId as string;
      const gate = backend.openProjectGates.get(pid);
      if (gate !== undefined) await gate;
      const openError = backend.failOpenFor.get(pid);
      if (openError !== undefined) throw openError;
      return summaryFor(pid);
    }
    case "set_active_project":
      backend.activeProjectId = args?.projectId as string;
      return null;
    case "reclaim_project_attachments":
      return null;
    case "list_agents": {
      const pid = (args?.projectId as string) ?? backend.activeProjectId;
      return backend.rosters.get(pid ?? "") ?? [];
    }
    case "create_agent":
    case "attach_agent": {
      if (cmd === "create_agent" && backend.createAgentGate) await backend.createAgentGate;
      if (cmd === "create_agent" && backend.createAgentFailFor.has(args?.harness as string)) {
        throw new Error(`disk full creating ${args?.harness as string}`);
      }
      const agent =
        backend.agentQueue.shift() ??
        ({
          id: `00000000-0000-7000-8000-00000000a${(++agentSeq).toString().padStart(3, "0")}`,
          project_id: backend.activeProjectId ?? "",
          name: args?.name as string,
          harness: args?.harness as AgentRecord["harness"],
          session_locator: null,
          ...((args?.selection as AgentSelection | undefined) ?? {
            model: null,
            effort: null,
            model_choices: [],
            effort_choices: [],
            compaction_limit: DEFAULT_COMPACTION_LIMIT[args?.harness as AgentRecord["harness"]],
          }),
          created_at: "2026-05-20T00:00:01Z",
        } satisfies AgentRecord);
      const pid = backend.activeProjectId ?? "";
      backend.rosters.set(pid, [...(backend.rosters.get(pid) ?? []), agent]);
      return agent;
    }
    case "load_project_conversation": {
      const pid = args?.projectId as string;
      backend.loadConvoCalls.push(pid);
      if (backend.failConvoFor.has(pid)) throw new Error("conversation load failed");
      return backend.conversations.get(pid) ?? { items: [], agents: [] };
    }
    case "send_message":
      return backend.sendMessageId;
    case "list_prompts":
      return backend.prompts;
    // The getting-started panel (no-project state) probes auth + install
    // status. Honor probeFailures so a "logged out" / "not installed" case
    // can be simulated; default to authed + installed.
    case "check_claude_auth":
    case "check_codex_auth":
    case "check_antigravity_auth":
      if (backend.probeFailures.has(cmd)) throw new Error(`auth failed: ${cmd}`);
      return null;
    case "get_harness_install_status": {
      if (backend.installGate) await backend.installGate;
      const installed = !backend.notInstalled.has(args?.harness as string);
      return {
        installed,
        version: installed ? "1.0.0" : null,
        path_source: backend.pathSource,
      };
    }
    case "await_harness_path":
      // Models the bounded wait: resolving the gate stands in for the capture
      // landing within budget; leaving it unset stands in for the wait expiring.
      if (backend.awaitPathGate) await backend.awaitPathGate;
      return backend.pathSource;
    case "get_preferences":
      if (backend.preferencesGate) await backend.preferencesGate;
      return {
        editor_command: null,
        terminal_app: "Terminal",
        diff_style: "side_by_side",
        show_builtin_prompts: true,
        show_builtin_workflows: true,
        claude_chrome_enabled: false,
        agent_defaults: backend.agentDefaults,
      };
    case "list_message_pins": {
      const projectId = args?.projectId as string;
      if (backend.failPinLoadFor.has(projectId)) throw new Error("pins file unreadable");
      return backend.pins.get(projectId) ?? [];
    }
    case "set_message_pin": {
      const projectId = args?.projectId as string;
      if (backend.failPinSaveFor.has(projectId)) throw new Error("pins file unwritable");
      const current = backend.pins.get(projectId) ?? [];
      const key = args?.key as string;
      const next =
        args?.pinned === true
          ? current.some((pin) => pin.key === key)
            ? current
            : [...current, { key, pinned_at: "2026-08-07T12:00:00Z" }]
          : current.filter((pin) => pin.key !== key);
      backend.pins.set(projectId, next);
      return next;
    }
    case "remove_message_pins": {
      const projectId = args?.projectId as string;
      if (backend.failPinSaveFor.has(projectId)) throw new Error("pins file unwritable");
      const keys = new Set(args?.keys as string[]);
      const next = (backend.pins.get(projectId) ?? []).filter((pin) => !keys.has(pin.key));
      backend.pins.set(projectId, next);
      return next;
    }
    case "migrate_message_pin": {
      const projectId = args?.projectId as string;
      const current = backend.pins.get(projectId) ?? [];
      const fromKey = args?.fromKey as string;
      const toKey = args?.toKey as string;
      const next = current.map((pin) => (pin.key === fromKey ? { ...pin, key: toKey } : pin));
      backend.pins.set(projectId, next);
      return next;
    }
    case "add_tracked_repo":
    case "remove_tracked_repo":
      return null;
    case "list_tracked_repos":
      return backend.trackedRepos;
    case "read_tracked_repo": {
      const root = args?.path as string;
      return backend.trackedRepos.find((r) => r.repo.root === root) ?? backend.trackedRepos[0];
    }
    case "fetch_repo":
      return null;
    case "branch_commits":
      return [];
    case "changed_files":
      return [];
    case "commit_changed_files":
      return { found: true, body: null, files: [] };
    case "file_diff":
    case "commit_file_diff":
      return {
        path: "",
        binary: false,
        truncated: false,
        too_large: false,
        too_large_bytes: null,
        hunks: [],
      };
    case "open_in_editor":
      if (backend.openEditorQueue.length > 0) return await backend.openEditorQueue.shift();
      if (backend.openEditorFailure !== null) throw new Error(backend.openEditorFailure);
      return null;
    case "project_session_fingerprints":
      // Reached once hiding stopped tearing the project down: it stays loaded,
      // so its periodic transcript-freshness check keeps running.
      return [];
    // Fire-and-forget display/notification writes. Recorded (order matters to the
    // reading-mode tests) but otherwise inert — the suppression policy they feed
    // lives in Rust and is tested there.
    case "remove_agent":
      if (backend.failRemoveAfterDeleting !== null) {
        for (const [pid, roster] of backend.rosters) {
          backend.rosters.set(
            pid,
            roster.filter((a) => a.id !== args?.agentId),
          );
        }
        throw new Error(backend.failRemoveAfterDeleting);
      }
      return null;
    case "set_visible_project":
      return null;
    case "mcp_status":
      return {
        enabled: false,
        port: 47_822,
        listening: false,
        error: null,
        token: null,
        url: "http://127.0.0.1:47822/mcp",
      };
    case "get_update_state":
      return { seq: 1, state: backend.updateState, running_version: "1.0.0" };
    case "notify":
      if (backend.notifyGate !== null) await backend.notifyGate;
      return null;
    default:
      throw new Error(`unexpected invoke call: ${cmd}`);
  }
});

vi.mock("@tauri-apps/api/core", () => ({
  Channel: SendResultChannel,
  invoke: (cmd: string, args?: Record<string, unknown>): Promise<unknown> => {
    if (cmd === "send_message" && args?.request !== undefined)
      return mockGroupedSend(invokeMock, args);
    return invokeMock(cmd, args);
  },
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: (event: string, handler: unknown) => listenMock(event, handler),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: (options: unknown) => openDialogMock(options),
}));

const DIR_A = "/tmp/sw-a";
const DIR_B = "/tmp/sw-b";

function listing(
  over: Partial<ProjectListing> & { id: string; directory: string },
): ProjectListing {
  return {
    name: "alpha",
    created_at: "2026-05-20T00:00:00Z",
    directory_available: true,
    last_activity: "2026-05-20T00:00:00Z",
    archived: false,
    ...over,
  };
}

function agent(over: Partial<AgentRecord> & { id: string; project_id: string }): AgentRecord {
  return {
    name: "assistant",
    harness: "claude_code",
    session_locator: { uuid: "33333333-3333-7000-8000-333333333333" },
    model: null,
    effort: null,
    model_choices: [],
    effort_choices: [],
    compaction_limit: DEFAULT_COMPACTION_LIMIT[over.harness ?? "claude_code"],
    created_at: "2026-05-20T00:00:01Z",
    ...over,
  };
}

/// Seed a directory with one project and (optionally) a roster + conversation,
/// so a test can mount straight into a populated workspace.
function seedProject(opts: {
  projectId: string;
  directory?: string;
  agents?: AgentRecord[];
  conversation?: ProjectConversation;
  available?: boolean;
  lastActivity?: string;
  name?: string;
}): void {
  const dir = opts.directory ?? DIR_A;
  backend.projects.push(
    listing({
      id: opts.projectId,
      directory: dir,
      name: opts.name ?? "alpha",
      directory_available: opts.available ?? true,
      last_activity: opts.lastActivity ?? "2026-05-20T00:00:00Z",
    }),
  );
  backend.rosters.set(opts.projectId, opts.agents ?? []);
  if (opts.conversation !== undefined) backend.conversations.set(opts.projectId, opts.conversation);
}

function mountApp() {
  return render(App);
}

// Drives the new-project dialog flow (choose folder → name → submit). The
// folder is resolved from the mocked native dialog; the project is created in
// DIR_A unless `folder` overrides it.
async function createNewProjectViaDialog(
  name: string,
  folder: string = DIR_A,
  triggerTestId = "welcome-add-project",
): Promise<void> {
  openDialogMock.mockResolvedValueOnce(folder);
  await fireEvent.click(screen.getByTestId(triggerTestId));
  await waitFor(() => expect(screen.getByTestId("new-project-form")).toBeInTheDocument());
  await fireEvent.click(screen.getByTestId("new-project-choose-folder"));
  const nameInput = screen.getByTestId("new-project-name") as HTMLInputElement;
  await fireEvent.input(nameInput, { target: { value: name } });
  await fireEvent.click(screen.getByTestId("new-project-submit"));
}

function projectRowByName(name: string): HTMLElement {
  const row = screen
    .getAllByTestId("project-row")
    .find((candidate) => within(candidate).queryByText(name) !== null);
  if (row === undefined) throw new Error(`missing project row ${name}`);
  return row;
}

function paneChipById(paneId: string): HTMLElement {
  const chip = screen
    .getAllByTestId("app-pane-tab")
    .find((candidate) => candidate.getAttribute("data-pane-id") === paneId);
  if (chip === undefined) throw new Error(`missing pane chip ${paneId}`);
  return chip;
}

async function expectComposeFocused(): Promise<void> {
  await waitFor(() => expect(document.activeElement).toBe(screen.getByTestId("compose-textarea")));
}

// create_agent calls (name + harness pairs) in invocation order. Projects just
// the two identity fields so seed-order assertions don't couple to the
// model/effort defaults each call also carries (covered by a dedicated test).
function createAgentCalls(): { name: string; harness: string }[] {
  return invokeMock.mock.calls
    .filter(([c]) => c === "create_agent")
    .map(([, a]) => {
      const args = a as { name: string; harness: string };
      return { name: args.name, harness: args.harness };
    });
}

function deferred<T>(): {
  promise: Promise<T>;
  resolve: (value: T | PromiseLike<T>) => void;
  reject: (reason?: unknown) => void;
} {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("App", () => {
  beforeEach(() => {
    backend = freshBackend();
    agentSeq = 0;
    listenCallbacks.clear();
    invokeMock.mockClear();
    listenMock.mockClear();
    openDialogMock.mockReset();
  });

  afterEach(async () => {
    // Unmount the rendered App *before* resetting the global stores. Auto-cleanup
    // runs last (LIFO: it registers at import, this hook registers later), so
    // without an explicit unmount here the store resets fire while the tree is
    // still live — its `$derived`/`$effect`s then churn against torn-down state
    // (empty repos, null install status), which destabilizes the reactive
    // runtime and intermittently hangs the next test's mount on slow CI.
    cleanup();
    // **Drained before anything is reset, and both coordinators, in this order.**
    // Each store runs a loop that re-reads shared state on every pass, and
    // `reset` only clears that state — it cannot stop a loop already running. A
    // survivor issues its `invoke` inside the *next* test, after `beforeEach`
    // cleared the mock, where it reads as that test's own call. The account
    // refresher is the one that corrupts a call count; the usage writer is here
    // because the same shape has the same fix.
    const accountUsage = await import("$lib/state/accountUsage.svelte");
    await accountUsage._testing.settled();
    const harnessUsage = await import("$lib/state/harnessUsage.svelte");
    await harnessUsage._testing.settled();
    const idx = await import("$lib/state/index.svelte");
    idx._testing.reset();
    const ws = await import("$lib/state/workspace.svelte");
    ws._testing.reset();
    const updates = await import("$lib/state/updates.svelte");
    updates._testing.reset();
    const ha = await import("$lib/harnessAvailability.svelte");
    ha._testing.reset();
    const compose = await import("$lib/state/composeStore");
    compose._testing.reset();
    const gv = await import("$lib/state/gitView.svelte");
    gv._testing.reset();
    const cp = await import("$lib/state/commandPalette.svelte");
    cp._testing.reset();
    const tp = await import("$lib/state/transcriptPreview.svelte");
    tp._testing.reset();
    const panes = await import("$lib/state/transcriptPanes.svelte");
    panes._testing.reset();
    const recipients = await import("$lib/state/recipientSelection.svelte");
    recipients._testing.reset();
    const lay = await import("$lib/layout.svelte");
    lay._testing.reset();
    const jump = await import("$lib/state/transcriptJump.svelte");
    jump._testing.reset();
    const pins = await import("$lib/state/messagePins.svelte");
    pins._testing.reset();
    const prefs = await import("$lib/preferences.svelte");
    prefs._testing.reset();
    const reading = await import("$lib/state/readingMode.svelte");
    reading._testing.reset();
    const completion = await import("$lib/state/sendCompletion");
    completion._testing.reset();
  });

  // --- harness availability banners (workspace empty → welcome) ---

  it("renders the welcome state (Add project) with no banners when probes succeed and no projects exist", async () => {
    await mountApp();
    expect(screen.getByText("Switchboard")).toBeInTheDocument();
    expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument();
    // With no projects the picker sidebar has nothing to show, so it (and its
    // re-open toggle) hide; the welcome screen carries the Add project affordance.
    expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument();
    expect(screen.queryByTestId("projects-sidebar-toggle")).not.toBeInTheDocument();
    await waitFor(() => expect(screen.queryByTestId(/^banner-/)).not.toBeInTheDocument());
  });

  it("the welcome screen's MCP button opens Settings at the MCP Server section", async () => {
    await mountApp();

    await fireEvent.click(screen.getByTestId("welcome-mcp-settings"));

    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("MCP Server");
    const settingsNav = within(screen.getByRole("navigation", { name: "Settings categories" }));
    expect(settingsNav.getByRole("button", { name: "MCP Server" })).toHaveAttribute(
      "aria-current",
      "page",
    );
    expect(screen.getByTestId("settings-panel-agent-access")).toBeVisible();
    await waitFor(() => expect(screen.getByTestId("agent-access-toggle")).toBeVisible());
    expect(screen.queryByTestId("agent-access-load-error")).not.toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("settings-back"));

    await waitFor(() => expect(screen.queryByTestId("settings-view")).not.toBeInTheDocument());
    expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument();
    expect(screen.getByTestId("welcome-mcp-settings")).toBeInTheDocument();
  });

  it("forces the projects sidebar open on startup when projects exist, even if it was left closed", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    // Simulates a relaunch after the user closed the sidebar in a prior
    // session (the persisted value would already read false by the time
    // App mounts) — the sidebar is the only project picker, so a launch
    // that finds projects behind a closed sidebar must reopen it.
    const { layout } = await import("$lib/layout.svelte");
    layout.projectsSidebarOpen = false;

    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
  });

  it("shows a missing Claude CLI in the welcome status list without a global banner", async () => {
    backend.notInstalled.add("claude_code");
    await mountApp();
    await waitFor(() =>
      expect(screen.getByTestId("harness-install-claude_code")).toHaveTextContent("Not installed"),
    );
    expect(screen.queryByTestId(/^banner-binary_missing-/)).not.toBeInTheDocument();
  });

  it("probes auth in the no-project getting-started surface, but renders no auth banner", async () => {
    // Auth status is proactive in exactly one place — the no-project
    // getting-started panel — and reactive everywhere else. So the panel
    // *does* probe auth here (that's its job), but the removed mid-work
    // surface must stay gone: no auth banner.
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("getting-started")).toBeInTheDocument());
    // The panel probes auth asynchronously (install → auth per harness); wait
    // for at least one auth probe to fire rather than checking synchronously.
    await waitFor(() => {
      const authCalls = invokeMock.mock.calls.filter(
        ([c]) =>
          c === "check_claude_auth" || c === "check_codex_auth" || c === "check_antigravity_auth",
      );
      expect(authCalls.length).toBeGreaterThan(0);
    });
    // The mid-work auth banner stays removed — that posture is the point.
    expect(screen.queryByTestId(/^banner-auth_missing-/)).not.toBeInTheDocument();
  });

  it("asks Codex for the account's quotas when the usage panel appears, and not before", async () => {
    // **The panel is the trigger, so there is exactly one read per launch.**
    // Launch used to ask as well, and because a request arriving mid-read
    // deliberately causes a further one rather than being answered from the
    // call in flight, the two spawned `codex app-server` twice for a number
    // with a single consumer — this panel, which refreshes itself on mount.
    //
    // The welcome state is asserted first because it is where the launch-time
    // call used to be observable: no project, no panel, and now no read.
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());
    expect(screen.queryByTestId("harness-usage")).not.toBeInTheDocument();
    // Drained before counting, so this asserts a settled total rather than a
    // moment before a read that was already on its way.
    const accountUsage = await import("$lib/state/accountUsage.svelte");
    await accountUsage._testing.settled();
    expect(invokeMock.mock.calls.filter(([c]) => c === "read_codex_account_usage")).toHaveLength(0);
  });

  it("reads the account's quotas once when a launch opens straight into the usage panel", async () => {
    // The common launch, and the one the duplicate cost: the right sidebar is a
    // persisted preference, so a user who left it open lands on a mounted usage
    // panel. Set explicitly — with it closed nothing mounts, and a
    // "reads exactly once" assertion would pass by reading zero times.
    const { layout } = await import("$lib/layout.svelte");
    layout.rightSidebarOpen = true;
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant", harness: "codex" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    // The roster, not the usage strip: the strip renders only once a reading
    // exists, and the read being asserted is what produces one. Waiting on it
    // would wait on the assertion's own outcome.
    await waitFor(() => expect(screen.getByTestId("sidebar-agent")).toBeInTheDocument());
    // **Wait for one, drain, then assert exactly one.** Draining first would
    // return immediately — nothing is in flight until the panel's mount effect
    // has run — and assert against zero. Asserting on `waitFor` alone would
    // resolve at the first read and never see a second, which is the whole
    // defect: the two are sequential, so one is a state the duplicate passes
    // through on its way to two.
    const accountUsage = await import("$lib/state/accountUsage.svelte");
    await waitFor(() =>
      expect(
        invokeMock.mock.calls.filter(([c]) => c === "read_codex_account_usage").length,
      ).toBeGreaterThan(0),
    );
    await accountUsage._testing.settled();
    expect(invokeMock.mock.calls.filter(([c]) => c === "read_codex_account_usage")).toHaveLength(1);
  });

  it("re-probes when the backend reports the login-shell PATH resolved", async () => {
    // The linchpin of the non-blocking PATH design: nothing waits for the shell,
    // so the first probes can be answered from an interim PATH. This event is
    // what replaces them. An event-name typo or a listener that never attached
    // would silently restore "Not installed for no reason" on every launch, with
    // every other test still green.
    backend.pathSource = "capturing";
    backend.notInstalled.add("claude_code");
    await mountApp();

    // A negative answer taken mid-capture is provisional — it must not render as
    // a confident absence with a Setup guide.
    await waitFor(() =>
      expect(screen.getByTestId("harness-install-claude_code")).toHaveTextContent("Checking…"),
    );
    expect(screen.queryByTestId("harness-setup-claude_code")).not.toBeInTheDocument();

    // The real PATH lands and finds the CLI after all.
    backend.pathSource = "login_shell";
    backend.notInstalled.delete("claude_code");
    // The store owns this listener and attaches it before its first probe.
    await waitFor(() => expect(listenCallbacks.has("harness_path_resolved")).toBe(true));
    fireTo("harness_path_resolved", undefined as unknown as NormalizedEvent);

    await waitFor(() =>
      expect(screen.getByTestId("harness-install-claude_code")).toHaveTextContent("Installed"),
    );
  });

  it("keeps missing CLI status out of global banners", async () => {
    backend.notInstalled.add("claude_code");
    backend.notInstalled.add("codex");
    await mountApp();
    await waitFor(() => {
      expect(screen.getByTestId("harness-install-claude_code")).toHaveTextContent("Not installed");
      expect(screen.getByTestId("harness-install-codex")).toHaveTextContent("Not installed");
    });
    expect(screen.queryByTestId(/^banner-binary_missing-/)).not.toBeInTheDocument();
  });

  // --- adding projects ---

  it("new project: choosing a folder + name creates the project, activates it, and auto-seeds an agent per auto-seed harness", async () => {
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");

    await waitFor(() => expect(screen.getByText("brand-new")).toBeInTheDocument());
    const createProjectCalls = invokeMock.mock.calls.filter(([c]) => c === "create_project");
    expect(createProjectCalls).toHaveLength(1);
    expect(createProjectCalls[0]?.[1]).toEqual({ name: "brand-new", directory: DIR_A });

    // All harnesses are installed and every one is auto-seeded
    // (no longer on individual plans) → one agent each for Claude/Codex/
    // Antigravity, in HARNESSES order. Multiple quick choices use the stable
    // harness name rather than naming only one possible configuration.
    await waitFor(() => expect(createAgentCalls()).toHaveLength(3));
    expect(createAgentCalls()).toEqual([
      { name: "claude", harness: "claude_code" },
      { name: "codex", harness: "codex" },
      { name: "antigravity", harness: "antigravity" },
    ]);
    // Auto-seeded → the roster is populated, not the empty first-agent prompt.
    await waitFor(() => expect(screen.getAllByTestId("sidebar-agent")).toHaveLength(3));
    expect(screen.queryByTestId("confirm-create-agent")).not.toBeInTheDocument();

    // Each seeded agent is born with its harness's complete default selection.
    const seededArgs = invokeMock.mock.calls
      .filter(([c]) => c === "create_agent")
      .map(
        ([, a]) =>
          a as {
            name: string;
            harness: string;
            selection: unknown;
          },
      );
    expect(seededArgs).toEqual([
      {
        name: "claude",
        harness: "claude_code",
        selection: {
          model: "opus",
          effort: "xhigh",
          model_choices: ["fable", "opus"],
          effort_choices: ["xhigh", "medium"],
          compaction_limit: "1m",
        },
      },
      {
        name: "codex",
        harness: "codex",
        selection: {
          model: "gpt-6.2-sol",
          effort: "xhigh",
          model_choices: ["gpt-6.3-astra", "gpt-6.2-sol"],
          effort_choices: ["xhigh", "medium"],
          compaction_limit: "auto",
        },
      },
      {
        name: "antigravity",
        harness: "antigravity",
        selection: {
          model: "gemini-4-neon",
          effort: "xhigh",
          model_choices: ["gemini-4-carbon", "gemini-4-neon"],
          effort_choices: ["xhigh", "medium"],
          compaction_limit: null,
        },
      },
    ]);
  });

  it("new project: applies the saved quick choices and defaults", async () => {
    backend.agentDefaults.claude_code = {
      model_choices: ["sonnet", "haiku"],
      effort_choices: ["medium", "low"],
      default_compaction_limit: "1m",
      default_model: "sonnet",
      default_effort: "medium",
    };
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("custom-defaults");

    await waitFor(() => expect(createAgentCalls()).toHaveLength(3));
    const claudeArgs = invokeMock.mock.calls.find(
      ([command, args]) => command === "create_agent" && args?.harness === "claude_code",
    )?.[1];
    expect(claudeArgs).toEqual({
      name: "claude",
      harness: "claude_code",
      selection: {
        model: "sonnet",
        effort: "medium",
        model_choices: ["sonnet", "haiku"],
        effort_choices: ["medium", "low"],
        compaction_limit: "1m",
      },
    });
  });

  it("new project: clears active effort but preserves choices for a no-effort default model", async () => {
    backend.agentDefaults.antigravity = {
      model_choices: ["no-effort-model", "three-level-model"],
      effort_choices: ["high", "medium"],
      default_compaction_limit: null,
      default_model: "no-effort-model",
      default_effort: "high",
    };
    await mountApp();
    await createNewProjectViaDialog("no-effort-default");

    await waitFor(() => expect(createAgentCalls()).toHaveLength(3));
    const antigravityArgs = invokeMock.mock.calls.find(
      ([command, args]) => command === "create_agent" && args?.harness === "antigravity",
    )?.[1];
    expect(antigravityArgs).toEqual({
      name: "antigravity",
      harness: "antigravity",
      selection: {
        model: "no-effort-model",
        effort: null,
        model_choices: ["no-effort-model", "three-level-model"],
        effort_choices: ["high", "medium"],
        compaction_limit: null,
      },
    });
  });

  it("new project: reports an Antigravity default with no compatible effort", async () => {
    backend.agentDefaults.antigravity = {
      model_choices: ["medium-only-model"],
      effort_choices: ["high"],
      default_compaction_limit: null,
      default_model: "medium-only-model",
      default_effort: "high",
    };
    await mountApp();
    await createNewProjectViaDialog("invalid-antigravity-default");

    await waitFor(() => expect(createAgentCalls()).toHaveLength(2));
    expect(await screen.findByTestId("banner-agent-create-failed-antigravity")).toHaveTextContent(
      "Couldn't create the Antigravity agent",
    );
  });

  it("new project waits for saved defaults before seeding agents", async () => {
    backend.agentDefaults.claude_code = {
      model_choices: ["sonnet", "haiku"],
      effort_choices: ["medium", "low"],
      default_compaction_limit: "1m",
      default_model: "sonnet",
      default_effort: "medium",
    };
    const preferencesGate = deferred<void>();
    backend.preferencesGate = preferencesGate.promise;
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("deferred-defaults");
    await waitFor(() =>
      expect(invokeMock.mock.calls.some(([command]) => command === "create_project")).toBe(true),
    );
    expect(createAgentCalls()).toHaveLength(0);

    preferencesGate.resolve();
    await waitFor(() => expect(createAgentCalls()).toHaveLength(3));
    const claudeArgs = invokeMock.mock.calls.find(
      ([command, args]) => command === "create_agent" && args?.harness === "claude_code",
    )?.[1];
    expect(claudeArgs).toEqual({
      name: "claude",
      harness: "claude_code",
      selection: {
        model: "sonnet",
        effort: "medium",
        model_choices: ["sonnet", "haiku"],
        effort_choices: ["medium", "low"],
        compaction_limit: "1m",
      },
    });
  });

  it("new project: seeds agents only for installed harnesses", async () => {
    backend.notInstalled.add("antigravity");
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");

    await waitFor(() => expect(createAgentCalls()).toHaveLength(2));
    expect(createAgentCalls()).toEqual([
      { name: "claude", harness: "claude_code" },
      { name: "codex", harness: "codex" },
    ]);
  });

  it("new project: with no harnesses installed, creates no agents and shows the first-agent prompt", async () => {
    for (const h of ALL_HARNESSES) backend.notInstalled.add(h);
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");

    // Lands in a usable (empty) project — the first-agent form, not an error.
    await waitFor(() => expect(screen.getByTestId("confirm-create-agent")).toBeInTheDocument());
    expect(createAgentCalls()).toHaveLength(0);
  });

  it("auto-create awaits a fresh probe — agents seed correctly even when the install probe is still pending at create time", async () => {
    // Hold the install probe pending so the store reports nothing installed
    // until released. The await in auto-create must close this window; without
    // it, installed() would read [] and seed zero agents.
    let release: () => void = () => {};
    backend.installGate = new Promise<void>((r) => (release = r));
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");
    // Project is created/activated, but auto-create is parked on the gated probe.
    await waitFor(() => expect(screen.getByText("brand-new")).toBeInTheDocument());
    expect(createAgentCalls()).toHaveLength(0);

    release();
    await waitFor(() => expect(createAgentCalls()).toHaveLength(3));
  });

  it("auto-create waits for the login-shell PATH — a CLI absent from the interim PATH still seeds", async () => {
    // Distinct from the probe-pending gate above. Here the *probe* answers
    // promptly, but from a PATH that is still being read — and on that interim
    // PATH the CLI is not found. Seeding from that answer would permanently omit
    // the agent, since nothing re-runs auto-create when the real PATH lands.
    // `settledHarnessAvailability` exists precisely to close this window.
    backend.pathSource = "capturing";
    backend.notInstalled.add("codex");
    let resolvePath: () => void = () => {};
    backend.awaitPathGate = new Promise<void>((r) => (resolvePath = r));
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");
    await waitFor(() => expect(screen.getByText("brand-new")).toBeInTheDocument());
    // Anchor on seeding having *reached* the wait before asserting it hasn't
    // created anything — otherwise "no agents yet" passes trivially against a
    // version that skips the wait entirely and simply hasn't got there yet.
    await waitFor(() =>
      expect(invokeMock.mock.calls.some(([cmd]) => cmd === "await_harness_path")).toBe(true),
    );
    expect(createAgentCalls()).toHaveLength(0);

    // The capture lands and finds codex after all.
    backend.pathSource = "login_shell";
    backend.notInstalled.delete("codex");
    resolvePath();

    await waitFor(() => expect(createAgentCalls()).toHaveLength(3));
    expect(screen.queryByTestId("banner-seed-path-unresolved")).not.toBeInTheDocument();
  });

  it("auto-create tells the user when it had to seed before the PATH resolved", async () => {
    // The other half of the same contract: the wait is bounded, so when it
    // expires seeding proceeds from the provisional answer — a frozen
    // non-dismissible dialog would be worse. But it must not be silent: a
    // project quietly missing an agent gives the user nothing to act on.
    backend.pathSource = "capturing";
    backend.notInstalled.add("codex");
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");

    await waitFor(() =>
      expect(screen.getByTestId("banner-seed-path-unresolved")).toBeInTheDocument(),
    );
    // Seeding still happened for what *was* found — a partial project beats none.
    expect(createAgentCalls().length).toBeGreaterThan(0);
  });

  it("new project: a failed agent create surfaces a dismissible banner and the rest still seed", async () => {
    backend.createAgentFailFor.add("codex");
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");

    // The other two still created; the failure is surfaced, not silent.
    await waitFor(() => expect(createAgentCalls()).toHaveLength(3));
    const banner = await screen.findByTestId("banner-agent-create-failed-codex");
    expect(banner).toHaveTextContent("Couldn't create the Codex agent");
    expect(screen.getAllByTestId("sidebar-agent")).toHaveLength(2);

    // Dismissible.
    await fireEvent.click(screen.getByTestId("banner-agent-create-failed-codex-dismiss"));
    expect(screen.queryByTestId("banner-agent-create-failed-codex")).not.toBeInTheDocument();
  });

  it("activating an existing project never auto-creates agents", async () => {
    seedProject({
      projectId: "p-existing",
      directory: DIR_A,
      name: "existing",
      agents: [agent({ id: "ag-1", project_id: "p-existing", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());

    await fireEvent.click(screen.getByText("existing"));
    await waitFor(() => expect(screen.getByTestId("unified-transcript")).toBeInTheDocument());
    expect(createAgentCalls()).toHaveLength(0);
  });

  it("the New Project dialog is non-dismissible while agents are seeding", async () => {
    // Hold the install probe so seeding parks mid-flight and the dialog stays
    // busy — the modal must not be dismissable into a half-created project.
    let release: () => void = () => {};
    backend.installGate = new Promise<void>((r) => (release = r));
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");

    // Parked on the gated probe: dialog still up, and the ✕ is gone (the
    // escape/outside paths are suppressed by the same `dismissible={false}`).
    expect(screen.getByTestId("new-project-form")).toBeInTheDocument();
    expect(screen.queryByTestId("dialog-close")).not.toBeInTheDocument();

    release();
    await waitFor(() => expect(screen.queryByTestId("new-project-form")).not.toBeInTheDocument());
  });

  it("seeding bails if the active project changes mid-flight (no agents scattered into the wrong project)", async () => {
    // Defense-in-depth for the active-project coupling: park the seed loop on
    // its first create (which proves activation completed and the id was
    // captured), flip the active project, then release. The captured-id guard
    // must stop the loop — only the single in-flight create lands (the
    // documented TOCTOU sliver the dialog belt covers), not all four.
    let release: () => void = () => {};
    backend.createAgentGate = new Promise<void>((r) => (release = r));
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");
    // First create issued and parked → activation is done, id captured.
    await waitFor(() => expect(createAgentCalls()).toHaveLength(1));

    // Active project changes out from under the parked seed.
    const ws = await import("$lib/state/workspace.svelte");
    ws.selection.activeProjectId = "some-other-project";

    release();
    await waitFor(() => expect(screen.queryByTestId("new-project-form")).not.toBeInTheDocument());
    // Guard bailed after the in-flight create — three more were prevented.
    expect(createAgentCalls()).toHaveLength(1);
  });

  it("new project: failed activation does not auto-seed agents", async () => {
    backend.failOpenFor.set("00000000-0000-7000-8000-0000000c0001", {
      type: "project_locked",
      message: "project is locked by another process",
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");

    await waitFor(() => expect(screen.getByTestId("activation-error")).toBeInTheDocument());
    expect(createAgentCalls()).toHaveLength(0);
  });

  it("new project: superseded activation does not auto-seed agents into another project", async () => {
    let releaseCreated!: () => void;
    backend.openProjectGates.set(
      "00000000-0000-7000-8000-0000000c0002",
      new Promise<void>((resolve) => {
        releaseCreated = resolve;
      }),
    );
    seedProject({
      projectId: "p-other",
      directory: DIR_B,
      name: "other",
      agents: [agent({ id: "ag-other", project_id: "p-other", name: "other-agent" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new", DIR_A, "add-project");
    await waitFor(() =>
      expect(projectRowByName("brand-new")).toHaveAttribute("data-active", "true"),
    );

    await fireEvent.click(within(projectRowByName("other")).getByText("other"));
    await waitFor(() => expect(projectRowByName("other")).toHaveAttribute("data-active", "true"));
    await waitFor(() => expect(backend.activeProjectId).toBe("p-other"));

    releaseCreated();
    await waitFor(() => expect(screen.queryByTestId("new-project-form")).not.toBeInTheDocument());

    expect(createAgentCalls()).toHaveLength(0);
    expect(backend.activeProjectId).toBe("p-other");
    expect(backend.rosters.get("p-other")).toHaveLength(1);
  });

  it("switching projects clears the auto-create failure banner", async () => {
    backend.createAgentFailFor.add("codex");
    seedProject({ projectId: "p-other", directory: DIR_B, name: "other", agents: [] });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await createNewProjectViaDialog("brand-new");
    await screen.findByTestId("banner-agent-create-failed-codex");

    await fireEvent.click(screen.getByText("other"));
    await waitFor(() =>
      expect(screen.queryByTestId("banner-agent-create-failed-codex")).not.toBeInTheDocument(),
    );
  });

  it("surfaces the not-persistable state distinctly from a fresh install", async () => {
    backend.persistable = false;
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("not-persistable-banner")).toBeInTheDocument());
    // The distinguishing signal is the banner above the welcome surface — not a
    // bare welcome with no warning. (With no projects the picker sidebar hides.)
    expect(screen.getByText("Switchboard")).toBeInTheDocument();
  });

  // --- workspace: project list + lazy activation ---

  it("eager-loads the flat project list across directories without hydrating transcripts", async () => {
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha" });
    seedProject({ projectId: "p-b", directory: DIR_B, name: "beta" });
    await mountApp();

    await waitFor(() => {
      expect(screen.getAllByTestId("project-row")).toHaveLength(2);
    });
    // Eager registry only — no project's conversation is hydrated at startup.
    expect(backend.loadConvoCalls).toEqual([]);
  });

  it("first activation loads the roster + hydrates once; re-activation does not re-hydrate", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    seedProject({ projectId: "p-b", directory: DIR_B, name: "beta" });
    await mountApp();
    await waitFor(() => expect(screen.getAllByTestId("project-row").length).toBe(2));

    const rowA = screen.getByText("alpha");
    await fireEvent.click(rowA);
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    // Hydration is fire-and-forget just after the roster renders.
    await waitFor(() => expect(backend.loadConvoCalls).toEqual(["p-a"]));

    // Switch to B then back to A — A must not re-hydrate.
    await fireEvent.click(screen.getByText("beta"));
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    expect(backend.loadConvoCalls.filter((p) => p === "p-a")).toHaveLength(1);
  });

  it("focuses the compose box after switching projects", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [agent({ id: "ag-2", project_id: "p-b", name: "helper" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getAllByTestId("project-row")).toHaveLength(2));

    await fireEvent.click(within(projectRowByName("alpha")).getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    await expectComposeFocused();

    await fireEvent.click(within(projectRowByName("beta")).getByText("beta"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    await expectComposeFocused();
  });

  it("selects a project row and clears the center pane while activation is pending", async () => {
    let releaseOpen!: () => void;
    backend.openProjectGates.set(
      "p-a",
      new Promise<void>((resolve) => {
        releaseOpen = resolve;
      }),
    );
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    const row = screen.getByTestId("project-row");

    await fireEvent.click(within(row).getByText("alpha"));

    expect(row).toHaveAttribute("data-active", "true");
    await waitFor(() => expect(screen.getByTestId("project-loading")).toBeInTheDocument());
    expect(screen.queryByTestId("compose-textarea")).not.toBeInTheDocument();
    // The loading layout reserves the agents sidebar's width and the compose
    // bar's height with empty shells, so the centered spinner doesn't jump
    // (sideways or vertically) once the real layout mounts for the next
    // loading state.
    expect(screen.getByTestId("project-loading-sidebar-shell")).toBeInTheDocument();
    expect(screen.getByTestId("project-loading-sidebar-shell")).toHaveStyle({ width: "280px" });
    expect(screen.getByTestId("project-loading-compose-shell")).toBeInTheDocument();

    releaseOpen();
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
  });

  it("dehighlights the previous project row as soon as a new activation starts", async () => {
    let releaseBeta!: () => void;
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [agent({ id: "ag-2", project_id: "p-b", name: "helper" })],
    });
    backend.openProjectGates.set(
      "p-b",
      new Promise<void>((resolve) => {
        releaseBeta = resolve;
      }),
    );
    await mountApp();
    await waitFor(() => expect(screen.getAllByTestId("project-row")).toHaveLength(2));

    const alphaRow = projectRowByName("alpha");
    const betaRow = projectRowByName("beta");
    await fireEvent.click(within(alphaRow).getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    expect(alphaRow).toHaveAttribute("data-active", "true");

    await fireEvent.click(within(betaRow).getByText("beta"));

    expect(betaRow).toHaveAttribute("data-active", "true");
    expect(alphaRow).toHaveAttribute("data-active", "false");
    expect(screen.getByTestId("project-loading")).toBeInTheDocument();
    expect(screen.queryByTestId("compose-textarea")).not.toBeInTheDocument();

    releaseBeta();
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
  });

  it("ignores stale activation completion after switching to another project", async () => {
    let releaseAlpha!: () => void;
    backend.openProjectGates.set(
      "p-a",
      new Promise<void>((resolve) => {
        releaseAlpha = resolve;
      }),
    );
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [agent({ id: "ag-2", project_id: "p-b", name: "helper" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getAllByTestId("project-row")).toHaveLength(2));

    const alphaRow = screen
      .getAllByTestId("project-row")
      .find((row) => within(row).queryByText("alpha") !== null);
    const betaRow = screen
      .getAllByTestId("project-row")
      .find((row) => within(row).queryByText("beta") !== null);
    if (alphaRow === undefined || betaRow === undefined) throw new Error("missing project rows");

    await fireEvent.click(within(alphaRow).getByText("alpha"));
    await waitFor(() => expect(alphaRow).toHaveAttribute("data-active", "true"));
    await fireEvent.click(within(betaRow).getByText("beta"));
    await waitFor(() => expect(betaRow).toHaveAttribute("data-active", "true"));
    await waitFor(() => expect(backend.activeProjectId).toBe("p-b"));

    releaseAlpha();
    await new Promise((resolve) => setTimeout(resolve, 10));

    expect(backend.activeProjectId).toBe("p-b");
    expect(betaRow).toHaveAttribute("data-active", "true");
  });

  it("Cmd+G selects the oldest unread completed project", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-a", project_id: "p-a", name: "alpha-agent" })],
      lastActivity: "2026-05-20T09:45:00Z",
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [agent({ id: "ag-b", project_id: "p-b", name: "beta-agent" })],
      lastActivity: "2026-05-20T09:46:00Z",
    });
    seedProject({
      projectId: "p-c",
      directory: "/tmp/sw-c",
      name: "charlie",
      agents: [agent({ id: "ag-c", project_id: "p-c", name: "charlie-agent" })],
      lastActivity: "2026-05-20T09:47:00Z",
    });
    seedProject({
      projectId: "p-d",
      directory: "/tmp/sw-d",
      name: "delta",
      agents: [agent({ id: "ag-d", project_id: "p-d", name: "delta-agent" })],
      lastActivity: "2026-05-20T09:48:00Z",
    });
    seedProject({
      projectId: "p-e",
      directory: "/tmp/sw-e",
      name: "echo",
      agents: [agent({ id: "ag-e", project_id: "p-e", name: "echo-agent" })],
      lastActivity: "2026-05-20T09:49:00Z",
    });
    await mountApp();
    await waitFor(() => expect(screen.getAllByTestId("project-row")).toHaveLength(5));
    await fireEvent.click(screen.getByText("echo"));
    await waitFor(() => expect(backend.activeProjectId).toBe("p-e"));

    const ws = await import("$lib/state/workspace.svelte");
    ws.backgroundCompletedProjectIds["p-a"] = true;
    ws.backgroundCompletedProjectIds["p-b"] = true;
    ws.backgroundCompletedProjectIds["p-c"] = true;
    await waitFor(() => expect(projectRowByName("alpha")).toHaveTextContent("alpha"));

    await fireEvent.keyDown(window, { key: "g", metaKey: true });

    await waitFor(() => expect(backend.activeProjectId).toBe("p-a"));
    expect(projectRowByName("alpha")).toHaveAttribute("data-active", "true");
    expect(screen.queryAllByTestId("project-completed")).toHaveLength(2);
  });

  it("Cmd+G does nothing when no project has an unread completed response", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-a", project_id: "p-a", name: "alpha-agent" })],
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [agent({ id: "ag-b", project_id: "p-b", name: "beta-agent" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getAllByTestId("project-row")).toHaveLength(2));
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(backend.activeProjectId).toBe("p-a"));

    await fireEvent.keyDown(window, { key: "g", metaKey: true });

    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(backend.activeProjectId).toBe("p-a");
    expect(projectRowByName("alpha")).toHaveAttribute("data-active", "true");
  });

  it("Cmd+G exits Git view before jumping to the unread project", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-a", project_id: "p-a", name: "alpha-agent" })],
      lastActivity: "2026-05-20T09:45:00Z",
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [agent({ id: "ag-b", project_id: "p-b", name: "beta-agent" })],
      lastActivity: "2026-05-20T09:46:00Z",
    });
    backend.trackedRepos = [
      {
        repo: {
          root: DIR_B,
          name: "beta-repo",
          default_branch: "main",
          available: true,
          is_bare: false,
          last_commit_at: null,
          local_branches: [],
          remote_branches: [],
          detached_worktrees: [],
        },
        linked_projects: {},
      } satisfies RepoListing,
    ];
    await mountApp();
    await waitFor(() => expect(screen.getAllByTestId("project-row")).toHaveLength(2));
    await fireEvent.click(screen.getByText("beta"));
    await waitFor(() => expect(backend.activeProjectId).toBe("p-b"));

    await fireEvent.click(screen.getByTestId("view-toggle-git"));
    await waitFor(() => expect(screen.getByTestId("git-view")).toBeInTheDocument());

    const ws = await import("$lib/state/workspace.svelte");
    ws.backgroundCompletedProjectIds["p-a"] = true;

    await fireEvent.keyDown(window, { key: "g", metaKey: true });

    await waitFor(() => expect(backend.activeProjectId).toBe("p-a"));
    expect(screen.queryByTestId("git-view")).not.toBeInTheDocument();
    expect(projectRowByName("alpha")).toHaveAttribute("data-active", "true");
  });

  it("switching projects is display-only: a backgrounded agent's listener still updates state", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [agent({ id: "ag-2", project_id: "p-b", name: "helper" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getAllByTestId("project-row").length).toBe(2));

    // Activate A (registers ag-1's listener), then switch to B.
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("beta"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    // A background turn for ag-1 (in directory A) arrives AFTER the switch.
    // Its listener must still be alive and update state — proving switching
    // didn't unregister it.
    const turnId = "88888888-8888-7000-8000-888888888888";
    fireTo(`agent:ag-1`, {
      type: "turn_start",
      turn_id: turnId,
      message_id: backend.sendMessageId,
      send_id: backend.sendMessageId,
      started_at: "2026-05-20T01:00:00Z",
    });
    fireTo(`agent:ag-1`, { type: "content_chunk", turn_id: turnId, kind: "text", text: "bg work" });

    // Switch back to A; the background turn's content is present.
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() =>
      expect(screen.getByTestId("unified-transcript")).toHaveTextContent("bg work"),
    );
  });

  // --- first agent + add agent ---

  it("assigns the first agent to a pane created while the project was empty", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const recipients = await import("$lib/state/recipientSelection.svelte");
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha", agents: [] });
    backend.agentQueue.push(
      agent({ id: "ag-first", project_id: "p-a", name: "claude", session_locator: null }),
    );
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());

    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("confirm-create-agent")).toBeInTheDocument());
    await fireEvent.click(await screen.findByTestId("app-pane-add"));
    const emptyLayout = panes.layoutFor("p-a", []);
    expect(emptyLayout.panes).toHaveLength(2);
    expect(emptyLayout.panes.every((pane) => pane.members.length === 0)).toBe(true);

    await fireEvent.click(screen.getByTestId("confirm-create-agent"));
    await waitFor(() => {
      expect(screen.getByTestId("unified-transcript")).toBeInTheDocument();
      expect(screen.getByTestId("compose-textarea")).toBeInTheDocument();
      expect(screen.getByTestId("sidebar")).toBeInTheDocument();
    });
    const populatedLayout = panes.layoutFor("p-a", ["ag-first"]);
    expect(populatedLayout.panes[0]!.members).toEqual(["ag-first"]);
    expect(populatedLayout.panes[1]!.members).toEqual([]);
    expect(recipients.selectionFor("p-a")).toEqual(["ag-first"]);
    const createCalls = invokeMock.mock.calls.filter(([c]) => c === "create_agent");
    expect(createCalls).toHaveLength(1);
    // The form preselects and submits Claude's defaults.
    expect(createCalls[0]?.[1]).toEqual({
      name: "claude",
      harness: "claude_code",
      selection: {
        model: "opus",
        effort: "xhigh",
        model_choices: ["fable", "opus"],
        effort_choices: ["xhigh", "medium"],
        compaction_limit: "1m",
      },
    });
  });

  it("loads an attached session's history through the project read, showing each message once", async () => {
    // The session ran in a terminal before Switchboard saw it, so its prompt
    // comes from the session file. Loading the agent on its own put that
    // prompt in the agent's column as well as the project's shared list.
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha", agents: [] });
    backend.agentQueue.push(
      agent({ id: "ag-att", project_id: "p-a", name: "claude", session_locator: null }),
    );
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("confirm-create-agent")).toBeInTheDocument());
    await waitFor(() => expect(backend.loadConvoCalls).toEqual(["p-a"]));
    backend.conversations.set("p-a", {
      items: [
        {
          kind: "user_message",
          id: "imported-1",
          send_id: null,
          agent_ids: ["ag-att"],
          text: "fix the build",
          at: "2026-05-20T00:00:01Z",
        },
        {
          kind: "agent_turn",
          turn_id: "reply-1",
          agent_id: "ag-att",
          send_id: null,
          started_at: "2026-05-20T00:00:02Z",
          ended_at: "2026-05-20T00:00:03Z",
          status: "complete",
          items: [{ item_kind: "text", kind: "text", text: "build fixed" }],
          hydration_key: "k1",
        },
      ],
      agents: [{ agent_id: "ag-att", warnings: [], load_error: null }],
    });

    await fireEvent.click(screen.getByTestId("mode-attach"));
    await fireEvent.input(screen.getByTestId("attach-session-id"), {
      target: { value: "01a12d13-2870-7f61-8000-000000000001" },
    });
    await fireEvent.click(screen.getByTestId("confirm-create-agent"));

    await waitFor(() => expect(screen.getByText("build fixed")).toBeInTheDocument());
    expect(backend.loadConvoCalls).toEqual(["p-a", "p-a"]);
    expect(screen.getAllByText("fix the build")).toHaveLength(1);
  });

  it("assigns the first agent to the pane already visible in a retained maximized layout", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const recipients = await import("$lib/state/recipientSelection.svelte");
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha", agents: [] });
    backend.agentQueue.push(
      agent({ id: "ag-first", project_id: "p-a", name: "claude", session_locator: null }),
    );
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("confirm-create-agent")).toBeInTheDocument());

    const pane2 = panes.createEmptyPane("p-a", []);
    panes.maximizePane("p-a", [], pane2);
    await fireEvent.click(screen.getByTestId("confirm-create-agent"));

    await waitFor(() => expect(screen.getByTestId("unified-transcript")).toBeInTheDocument());
    const populatedLayout = panes.layoutFor("p-a", ["ag-first"]);
    expect(populatedLayout.maximized).toBe(pane2);
    expect(populatedLayout.panes[0]!.members).toEqual([]);
    expect(populatedLayout.panes[1]!.members).toEqual(["ag-first"]);
    expect(recipients.selectionFor("p-a")).toEqual(["ag-first"]);
  });

  it("add agent via the sidebar fills the oldest visible empty pane and targets it", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const recipients = await import("$lib/state/recipientSelection.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.agentQueue.push(
      agent({
        id: "ag-2",
        project_id: "p-a",
        name: "second",
        harness: "codex",
        session_locator: null,
      }),
    );
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    const pane2 = panes.createEmptyPane("p-a", ["ag-1"]);
    recipients.setRecipients("p-a", ["ag-1"]);

    const listenBefore = listenMock.mock.calls.length;
    await fireEvent.click(screen.getByTestId("sidebar-add-agent"));
    await waitFor(() => expect(screen.getByTestId("dialog-content")).toBeInTheDocument());
    const modal = screen.getByTestId("dialog-content");
    const nameInput = within(modal).getByTestId("agent-name") as HTMLInputElement;
    await fireEvent.input(nameInput, { target: { value: "second" } });
    await fireEvent.click(within(modal).getByTestId("harness-codex"));
    await fireEvent.click(within(modal).getByTestId("confirm-create-agent"));

    await waitFor(() => {
      const names = screen.getAllByTestId("agent-name");
      expect(names.some((n) => n.textContent === "second")).toBe(true);
    });
    expect(listenMock.mock.calls.length).toBe(listenBefore + 1);
    expect(listenMock.mock.calls.at(-1)?.[0]).toBe("agent:ag-2");
    expect(
      panes.layoutFor("p-a", ["ag-1", "ag-2"]).panes.find((pane) => pane.id === pane2)?.members,
    ).toEqual(["ag-2"]);
    // Same as Cmd+clicking the pane it filled: the new agent is the recipient,
    // and the cursor is in the composer once the dialog has closed.
    expect(recipients.selectionFor("p-a")).toEqual(["ag-2"]);
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId("compose-textarea")),
    );
  });

  it("add agent via the sidebar leaves the selection alone when no pane is empty", async () => {
    const recipients = await import("$lib/state/recipientSelection.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.agentQueue.push(
      agent({
        id: "ag-2",
        project_id: "p-a",
        name: "second",
        harness: "codex",
        session_locator: null,
      }),
    );
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    recipients.setRecipients("p-a", ["ag-1"]);

    await fireEvent.click(screen.getByTestId("sidebar-add-agent"));
    await waitFor(() => expect(screen.getByTestId("dialog-content")).toBeInTheDocument());
    const modal = screen.getByTestId("dialog-content");
    await fireEvent.input(within(modal).getByTestId("agent-name"), {
      target: { value: "second" },
    });
    await fireEvent.click(within(modal).getByTestId("harness-codex"));
    await fireEvent.click(within(modal).getByTestId("confirm-create-agent"));

    await waitFor(() => expect(screen.queryByTestId("dialog-content")).not.toBeInTheDocument());
    await waitFor(() => {
      const names = screen.getAllByTestId("agent-name");
      expect(names.some((n) => n.textContent === "second")).toBe(true);
    });
    expect(recipients.selectionFor("p-a")).toEqual(["ag-1"]);
    expect(document.activeElement).not.toBe(screen.getByTestId("compose-textarea"));
  });

  // --- post-restart merged conversation ---

  it("renders the merged post-restart conversation: grouped user message, agent content, and failed/cancelled markers", async () => {
    const convo: ProjectConversation = {
      items: [
        {
          kind: "user_message",
          id: "s-1",
          send_id: "s-1",
          agent_ids: ["ag-1"],
          text: "do the thing",
          at: "2026-05-20T00:00:00Z",
        },
        {
          kind: "agent_turn",
          turn_id: "t-done",
          agent_id: "ag-1",
          started_at: "2026-05-20T00:00:00Z",
          ended_at: "2026-05-20T00:00:02Z",
          status: "complete",
          items: [{ item_kind: "text", kind: "text", text: "did the thing" }],
          usage: null,
        },
        // A failed send and a cancelled send, each at its own send's instant.
        {
          kind: "user_message",
          id: "s-2",
          send_id: "s-2",
          agent_ids: ["ag-1"],
          text: "second ask",
          at: "2026-05-20T00:01:00Z",
        },
        {
          kind: "outcome",
          turn_id: "t-fail",
          send_id: "s-2",
          agent_id: "ag-1",
          status: "failed",
          reason: "boom",
          at: "2026-05-20T00:01:00Z",
        },
        {
          kind: "user_message",
          id: "s-3",
          send_id: "s-3",
          agent_ids: ["ag-1"],
          text: "third ask",
          at: "2026-05-20T00:02:00Z",
        },
        {
          kind: "outcome",
          turn_id: "t-cancel",
          send_id: "s-3",
          agent_id: "ag-1",
          status: "cancelled",
          reason: "user",
          at: "2026-05-20T00:02:00Z",
        },
      ],
      agents: [
        { agent_id: "ag-1", meta: null, last_rate_limit: null, warnings: [], load_error: null },
      ],
    };
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
      conversation: convo,
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));

    await waitFor(() => {
      expect(screen.getByTestId("unified-transcript")).toHaveTextContent("did the thing");
    });
    const transcript = screen.getByTestId("unified-transcript");
    expect(transcript).toHaveTextContent("do the thing");
    // The failed and cancelled markers render (from the journal overlay).
    expect(within(transcript).getByTestId("outcome-failed")).toBeInTheDocument();
    expect(within(transcript).getByTestId("outcome-cancelled")).toBeInTheDocument();

    // The user message renders once per send (grouped), not duplicated.
    const userRows = within(transcript)
      .getAllByTestId("turn")
      .filter((el) => el.getAttribute("data-role") === "user");
    expect(userRows).toHaveLength(3);

    // A marker never sorts above the prompt that caused it: within the
    // rendered order, each user message precedes its same-instant marker.
    const order = transcript.textContent ?? "";
    expect(order.indexOf("second ask")).toBeLessThan(order.indexOf("boom"));
    expect(order.indexOf("third ask")).toBeLessThan(order.indexOf("cancelled"));
  });

  // --- E2E send ---

  it("E2E send: send → turn_start → content_chunk → turn_end → agent_idle renders and unblocks Send", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const textarea = screen.getByTestId("compose-textarea") as HTMLTextAreaElement;
    await fireEvent.input(textarea, { target: { value: "hi" } });
    await fireEvent.click(screen.getByTestId("compose-send"));

    await waitFor(() => {
      const sendCalls = invokeMock.mock.calls.filter(([c]) => c === "send_message");
      expect(sendCalls).toHaveLength(1);
      expect(sendCalls[0]?.[1]).toMatchObject({ agentId: "ag-1", prompt: "hi" });
      // A frontend-minted send_id rides along on every send.
      expect(typeof (sendCalls[0]?.[1] as { sendId?: unknown }).sendId).toBe("string");
    });

    const turnId = "88888888-8888-7000-8000-888888888888";
    const channel = "agent:ag-1";
    fireTo(channel, {
      type: "turn_start",
      turn_id: turnId,
      message_id: backend.sendMessageId,
      send_id: backend.sendMessageId,
      started_at: "2026-05-20T00:00:00Z",
    });
    fireTo(channel, { type: "content_chunk", turn_id: turnId, kind: "text", text: "hello back" });
    fireTo(channel, {
      type: "turn_end",
      turn_id: turnId,
      outcome: { status: "completed" },
      ended_at: "2026-05-20T00:00:01Z",
      usage: null,
    });
    fireTo(channel, { type: "agent_idle", agent_id: "ag-1" });

    await waitFor(() =>
      expect(screen.getByTestId("unified-transcript")).toHaveTextContent("hello back"),
    );
    await fireEvent.input(textarea, { target: { value: "again" } });
    await waitFor(() => expect(screen.getByTestId("compose-send")).not.toBeDisabled());
  });

  it("updates Codex meters and completes a send while Antigravity usage is stalled", async () => {
    const { layout } = await import("$lib/layout.svelte");
    layout.rightSidebarOpen = true;
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant", harness: "antigravity" })],
    });
    const agyRead = deferred<null>();
    const dispatch = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (cmd, args) => {
      if (cmd === "read_antigravity_account_usage") return agyRead.promise;
      if (cmd === "read_codex_account_usage") {
        return {
          rateLimitsByLimitId: { codex: { normalModelSlug: null, primary: { usedPercent: 32 } } },
        };
      }
      return dispatch(cmd, args);
    });
    try {
      await mountApp();
      await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
      await fireEvent.click(screen.getByText("alpha"));
      await waitFor(() => {
        expect(
          invokeMock.mock.calls.some(([cmd]) => cmd === "read_antigravity_account_usage"),
        ).toBe(true);
        expect(screen.getByTestId("harness-usage-codex")).toHaveTextContent("32%");
      });

      const textarea = screen.getByTestId("compose-textarea");
      const send = screen.getByTestId("compose-send");
      await fireEvent.input(textarea, { target: { value: "hi" } });
      await fireEvent.click(send);
      await waitFor(() =>
        expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "send_message")).toHaveLength(1),
      );

      const turnId = "88888888-8888-7000-8000-888888888888";
      const channel = "agent:ag-1";
      fireTo(channel, {
        type: "turn_start",
        turn_id: turnId,
        message_id: backend.sendMessageId,
        send_id: backend.sendMessageId,
        started_at: "2026-05-20T00:00:00Z",
      });
      fireTo(channel, { type: "content_chunk", turn_id: turnId, kind: "text", text: "hello back" });
      fireTo(channel, {
        type: "turn_end",
        turn_id: turnId,
        outcome: { status: "completed" },
        ended_at: "2026-05-20T00:00:01Z",
        usage: null,
      });
      fireTo(channel, { type: "agent_idle", agent_id: "ag-1" });
      await waitFor(() => {
        expect(screen.getByTestId("unified-transcript")).toHaveTextContent("hello back");
        expect(screen.getByTestId("sidebar-agent")).toHaveAttribute("data-activity", "idle");
      });

      await fireEvent.input(textarea, { target: { value: "again" } });
      await waitFor(() => expect(send).not.toBeDisabled());
      await fireEvent.click(send);
      await waitFor(() =>
        expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "send_message")).toHaveLength(2),
      );
    } finally {
      agyRead.resolve(null);
      invokeMock.mockImplementation(dispatch);
    }
  });

  it("E2E reactive auth: AuthFailure turn renders the authored message in the transcript (no banner)", async () => {
    // Reactive-auth surface: with no proactive auth banner or picker gate,
    // a logged-out harness must still be discoverable — by sending. The
    // adapter authors the AuthFailure message, and the transcript renders
    // any failed turn's error text verbatim. This test exercises the full
    // path (compose → send → turn_start → turn_end(AuthFailure)) and
    // asserts the user sees the authored copy where they actually look
    // (the transcript), not a banner.
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant", harness: "codex" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const textarea = screen.getByTestId("compose-textarea") as HTMLTextAreaElement;
    await fireEvent.input(textarea, { target: { value: "hi" } });
    await fireEvent.click(screen.getByTestId("compose-send"));

    const turnId = "99999999-9999-7000-8000-999999999999";
    const channel = "agent:ag-1";
    fireTo(channel, {
      type: "turn_start",
      turn_id: turnId,
      message_id: backend.sendMessageId,
      send_id: backend.sendMessageId,
      started_at: "2026-05-20T00:00:00Z",
    });
    fireTo(channel, {
      type: "turn_end",
      turn_id: turnId,
      outcome: {
        status: "failed",
        kind: "auth_failure",
        message: "Codex authentication required — run `codex login`",
      },
      ended_at: "2026-05-20T00:00:01Z",
      usage: null,
    });
    fireTo(channel, { type: "agent_idle", agent_id: "ag-1" });

    // The authored message lands in the transcript — same path any failed
    // turn takes (the absence of a per-kind render is intentional).
    await waitFor(() =>
      expect(screen.getByTestId("unified-transcript")).toHaveTextContent(
        "Codex authentication required — run `codex login`",
      ),
    );
    // And the auth-banner posture is preserved: auth failures render in the transcript only.
    expect(screen.queryByTestId(/^banner-auth_missing-/)).not.toBeInTheDocument();
  });

  it("a failed activation shows a center error + retry, not an endless loading state", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.failOpenFor.set("p-a", {
      type: "project_locked",
      message: "project p-a is already open in another Switchboard process",
    });
    const lockedRow = backend.projects.find((project) => project.id === "p-a");
    if (lockedRow === undefined) throw new Error("expected seeded project");
    lockedRow.directory_available = false;
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());

    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("activation-error")).toBeInTheDocument());
    expect(screen.queryByTestId("project-loading")).not.toBeInTheDocument();
    expect(screen.queryByTestId("activation-delete")).not.toBeInTheDocument();

    // Recover and retry — the project opens.
    backend.failOpenFor.delete("p-a");
    await fireEvent.click(screen.getByTestId("activation-retry"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    expect(screen.queryByTestId("activation-error")).not.toBeInTheDocument();
  });

  it("does not offer deletion for an unknown activation failure on an available project", async () => {
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha", agents: [] });
    backend.failOpenFor.set("p-a", {
      type: "future_failure",
      message: "a newer backend failure",
    });
    await mountApp();

    await fireEvent.click(await screen.findByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("activation-error")).toBeInTheDocument());
    expect(screen.queryByTestId("activation-delete")).not.toBeInTheDocument();
  });

  it("offers deletion when an unavailable project reports an unclassified failure", async () => {
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha", agents: [] });
    const row = backend.projects.find((project) => project.id === "p-a");
    if (row === undefined) throw new Error("expected seeded project");
    row.directory_available = false;
    backend.failOpenFor.set("p-a", { type: "other", message: "directory disappeared" });
    await mountApp();

    await fireEvent.click(await screen.findByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("activation-delete")).toBeInTheDocument());
  });

  it("deletes a project from the activation-error state after inline confirmation", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.failOpenFor.set("p-a", {
      type: "project_not_loaded",
      message: "project p-a is not loaded",
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());

    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("activation-error")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("activation-delete"));

    expect(screen.getByTestId("activation-delete-cancel")).toBeInTheDocument();
    expect(screen.getByTestId("activation-delete-confirm")).toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith("delete_project", expect.anything());

    await fireEvent.click(screen.getByTestId("activation-delete-confirm"));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("delete_project", { projectId: "p-a" }),
    );
    await waitFor(() => expect(screen.queryByTestId("activation-error")).not.toBeInTheDocument());
    expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument();
  });

  it("shares pending deletion across the activation error and project row", async () => {
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha", agents: [] });
    backend.failOpenFor.set("p-a", {
      type: "project_not_loaded",
      message: "project p-a is not loaded",
    });
    let releaseDelete!: () => void;
    backend.deleteProjectGates.set(
      "p-a",
      new Promise<void>((resolve) => {
        releaseDelete = resolve;
      }),
    );
    await mountApp();
    await fireEvent.click(await screen.findByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("activation-delete")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("activation-delete"));
    await fireEvent.click(screen.getByTestId("activation-delete-confirm"));
    await waitFor(() => expect(screen.getByTestId("activation-delete-confirm")).toBeDisabled());

    await fireEvent.click(screen.getByTestId("project-actions-trigger"));
    expect(await screen.findByTestId("project-action-delete")).toHaveAttribute(
      "aria-disabled",
      "true",
    );

    const ws = await import("$lib/state/workspace.svelte");
    const shared = ws.deleteProject("p-a");
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "delete_project")).toHaveLength(1);
    releaseDelete();
    await shared;
  });

  it("keeps a deletion failure visible in the shared app banner", async () => {
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha", agents: [] });
    backend.failOpenFor.set("p-a", {
      type: "project_not_loaded",
      message: "project p-a is not loaded",
    });
    backend.failDeleteFor.set("p-a", "disk busy");
    await mountApp();
    await fireEvent.click(await screen.findByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("activation-delete")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("activation-delete"));
    await fireEvent.click(screen.getByTestId("activation-delete-confirm"));

    const banner = await screen.findByTestId("banner-project-delete-failed-p-a");
    expect(banner).toHaveTextContent("Couldn't delete alpha: disk busy");
    expect(screen.getByTestId("project-row")).toBeInTheDocument();
  });

  it("an unreadable workspace with no recovered directories shows the not-persistable banner, not welcome", async () => {
    backend.persistable = false; // empty dirs + not persistable
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("not-persistable-banner")).toBeInTheDocument());
    expect(screen.queryByText("Open working directory")).not.toBeInTheDocument();
  });

  it("a whole-project conversation load failure shows the load-failed banner; live sends still work", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.failConvoFor.add("p-a");
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());

    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    await waitFor(() => expect(screen.getByTestId("transcript-load-failed")).toBeInTheDocument());
  });

  it("a per-agent transcript load error surfaces in the sidebar without blanking the project", async () => {
    const convo: ProjectConversation = {
      items: [
        {
          kind: "agent_turn",
          turn_id: "t-ok",
          agent_id: "ag-ok",
          started_at: "2026-05-20T00:00:00Z",
          ended_at: "2026-05-20T00:00:01Z",
          status: "complete",
          items: [{ item_kind: "text", kind: "text", text: "healthy history" }],
          usage: null,
        },
      ],
      agents: [
        { agent_id: "ag-ok", meta: null, last_rate_limit: null, warnings: [], load_error: null },
        {
          agent_id: "ag-bad",
          meta: null,
          last_rate_limit: null,
          warnings: [],
          load_error: "corrupt sidecar",
        },
      ],
    };
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-ok", project_id: "p-a", name: "healthy" }),
        agent({
          id: "ag-bad",
          project_id: "p-a",
          name: "broken",
          harness: "codex",
          session_locator: null,
        }),
      ],
      conversation: convo,
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));

    await waitFor(() =>
      expect(screen.getByTestId("unified-transcript")).toHaveTextContent("healthy history"),
    );
    await waitFor(() =>
      expect(screen.getByTestId("agent-hydration-error")).toHaveTextContent("corrupt sidecar"),
    );
    // The same per-agent failure also surfaces as pinned transcript-region
    // chrome (where the user is looking), naming the agent — without blanking
    // the healthy agent's history.
    expect(screen.getByTestId("agent-hydration-failed")).toHaveTextContent(
      "Couldn't load broken's history",
    );
  });

  // --- sidebar collapse / expand ---

  it("projects sidebar: toggle collapses and re-opens; the control moves between sidebar and title bar", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    // The toggle is inside the sidebar when open.
    const sidebar = screen.getByTestId("projects-sidebar");
    expect(within(sidebar).getByTestId("projects-sidebar-toggle")).toBeInTheDocument();

    // Collapse — same testid, but now lives in the center title bar.
    await fireEvent.click(within(sidebar).getByTestId("projects-sidebar-toggle"));
    await waitFor(() => expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument());
    // Re-open control is now in the DOM (in the title bar).
    expect(screen.getByTestId("projects-sidebar-toggle")).toBeInTheDocument();

    // Re-open.
    await fireEvent.click(screen.getByTestId("projects-sidebar-toggle"));
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
  });

  it("agents sidebar: toggle hides and re-shows the sidebar while the title bar persists", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    expect(screen.getByTestId("agents-sidebar-toggle")).toBeInTheDocument();

    // Hide.
    await fireEvent.click(screen.getByTestId("agents-sidebar-toggle"));
    await waitFor(() => expect(screen.queryByTestId("sidebar")).not.toBeInTheDocument());
    // Title bar (breadcrumb) and compose area remain usable.
    expect(screen.getByTestId("breadcrumb")).toBeInTheDocument();
    expect(screen.getByTestId("compose-textarea")).toBeInTheDocument();

    // Re-show.
    await fireEvent.click(screen.getByTestId("agents-sidebar-toggle"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
  });

  it("switches the right sidebar between agents and pins while preserving separate widths", async () => {
    const { layout } = await import("$lib/layout.svelte");
    layout.agentsSidebarWidth = 275;
    layout.pinsSidebarWidth = 390;
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    expect(screen.getByTestId("sidebar")).toHaveStyle({ width: "275px" });

    const pinsMode = screen.getByTestId("right-sidebar-mode-pins");
    await fireEvent.click(pinsMode);
    await waitFor(() => expect(screen.getByTestId("pins-sidebar")).toBeInTheDocument());
    expect(screen.queryByTestId("sidebar")).not.toBeInTheDocument();
    expect(screen.getByTestId("pins-sidebar")).toHaveStyle({ width: "390px" });
    expect(pinsMode).toHaveAttribute("aria-checked", "true");
    expect(screen.queryByTestId("tooltip-content")).not.toBeInTheDocument();

    await fireEvent.pointerLeave(pinsMode);
    await fireEvent.pointerEnter(pinsMode);
    await waitFor(() => expect(screen.getByTestId("tooltip-content")).toHaveTextContent("Pins"));
    window.dispatchEvent(new Event("blur"));
    await waitFor(() => expect(screen.queryByTestId("tooltip-content")).not.toBeInTheDocument());
    window.dispatchEvent(new Event("focus"));
    await fireEvent.focus(pinsMode);
    expect(screen.queryByTestId("tooltip-content")).not.toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("agents-sidebar-toggle"));
    expect(screen.queryByTestId("pins-sidebar")).not.toBeInTheDocument();
    await fireEvent.click(screen.getByTestId("right-sidebar-mode-agents"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    expect(screen.getByTestId("sidebar")).toHaveStyle({ width: "275px" });

    const agentsMode = screen.getByTestId("right-sidebar-mode-agents");
    const sidebarToggle = screen.getByTestId("agents-sidebar-toggle");
    const commandDivider = screen.getByTestId("right-sidebar-command-divider");
    const paletteButton = screen.getByTestId("command-palette-button");
    const projectsMode = screen.getByTestId("view-toggle-projects");
    expect(
      agentsMode.compareDocumentPosition(sidebarToggle) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).not.toBe(0);
    expect(
      sidebarToggle.compareDocumentPosition(commandDivider) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).not.toBe(0);
    expect(
      commandDivider.compareDocumentPosition(paletteButton) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).not.toBe(0);
    expect(
      paletteButton.compareDocumentPosition(projectsMode) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).not.toBe(0);
  });

  it("restores the Pins scroll position after switching to Agents and back", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("right-sidebar-mode-pins"));
    await waitFor(() => expect(screen.getByTestId("pins-sidebar")).toBeInTheDocument());

    const pinsScroll = screen.getByTestId("pins-scroll");
    pinsScroll.scrollTop = 137;
    await fireEvent.scroll(pinsScroll);

    await fireEvent.click(screen.getByTestId("right-sidebar-mode-agents"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("right-sidebar-mode-pins"));
    await waitFor(() => expect(screen.getByTestId("pins-scroll").scrollTop).toBe(137));
  });

  it("restores the selected right-sidebar content for each project", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "alice" })],
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [agent({ id: "ag-2", project_id: "p-b", name: "bob" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    await fireEvent.click(within(projectRowByName("alpha")).getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("right-sidebar-mode-pins"));
    await waitFor(() => expect(screen.getByTestId("pins-sidebar")).toBeInTheDocument());

    await fireEvent.click(within(projectRowByName("beta")).getByText("beta"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    expect(screen.getByTestId("right-sidebar-mode-agents")).toHaveAttribute("aria-checked", "true");

    await fireEvent.click(within(projectRowByName("alpha")).getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("pins-sidebar")).toBeInTheDocument());
    expect(screen.getByTestId("right-sidebar-mode-pins")).toHaveAttribute("aria-checked", "true");

    await fireEvent.click(within(projectRowByName("beta")).getByText("beta"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
  });

  it("toggles Agents and Pins with ⌘⌥P and reopens the right sidebar", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("agents-sidebar-toggle"));
    await waitFor(() => expect(screen.queryByTestId("sidebar")).not.toBeInTheDocument());
    await fireEvent.keyDown(window, { key: "π", code: "KeyP", metaKey: true, altKey: true });
    await waitFor(() => expect(screen.getByTestId("pins-sidebar")).toBeInTheDocument());
    expect(screen.getByTestId("right-sidebar-mode-pins")).toHaveAttribute("aria-checked", "true");

    await fireEvent.keyDown(window, { key: "π", code: "KeyP", metaKey: true, altKey: true });
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    expect(screen.getByTestId("right-sidebar-mode-agents")).toHaveAttribute("aria-checked", "true");
  });

  // --- compact transcript header control ---

  it("shows the compact transcript toggle for an open project with agents and hides it in Git view", async () => {
    seedProject({
      projectId: "p-a",
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() =>
      expect(screen.getByTestId("transcript-compact-toggle")).toBeInTheDocument(),
    );
    const paneAdd = screen.getByTestId("app-pane-add");
    const compact = screen.getByTestId("transcript-compact-toggle");
    const projectsToggle = screen.getByTestId("view-toggle-projects");
    const tabStrip = screen.getByTestId("app-pane-tab-strip");
    expect(screen.queryByTestId("app-pane-tab")).not.toBeInTheDocument();
    expect(tabStrip).not.toContainElement(paneAdd);
    expect(tabStrip).not.toContainElement(compact);
    expect(paneAdd.compareDocumentPosition(compact) & Node.DOCUMENT_POSITION_FOLLOWING).not.toBe(0);
    expect(
      compact.compareDocumentPosition(projectsToggle) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).not.toBe(0);

    // The Git view is a full takeover — the compact control is irrelevant there.
    await fireEvent.click(screen.getByTestId("view-toggle-git"));
    await waitFor(() =>
      expect(screen.queryByTestId("transcript-compact-toggle")).not.toBeInTheDocument(),
    );
  });

  it("does not show transcript controls or a redundant pane chip for a project with no agents", async () => {
    seedProject({ projectId: "p-a", name: "alpha", agents: [] });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("breadcrumb")).toHaveTextContent("alpha"));
    expect(screen.queryByTestId("transcript-compact-toggle")).not.toBeInTheDocument();
    await screen.findByTestId("app-pane-add");
    expect(screen.queryByTestId("app-pane-tab")).not.toBeInTheDocument();
  });

  it("automatically removes unavailable pins after the last agent is gone", async () => {
    seedProject({ projectId: "p-a", name: "alpha", agents: [] });
    backend.pins.set("p-a", [
      { key: "agent:hydration:removed-agent:old-message", pinned_at: "2026-08-07T12:00:00Z" },
    ]);
    await mountApp();
    await fireEvent.click(await screen.findByText("alpha"));

    const agentsMode = await screen.findByTestId("right-sidebar-mode-agents");
    expect(agentsMode).toHaveAttribute("aria-disabled", "true");
    await fireEvent.click(screen.getByTestId("right-sidebar-mode-pins"));
    await waitFor(() => expect(screen.getByTestId("pins-sidebar")).toBeInTheDocument());
    await waitFor(() => expect(backend.pins.get("p-a")).toEqual([]));
    expect(screen.queryByTestId("pinned-missing")).not.toBeInTheDocument();
    expect(screen.getByTestId("pins-empty")).toBeInTheDocument();
    expect(screen.getByTestId("right-sidebar-mode-pins")).toBeInTheDocument();
    expect(screen.getByTestId("agents-sidebar-toggle")).toBeInTheDocument();
  });

  it("surfaces pin load failures globally and retries them", async () => {
    seedProject({ projectId: "p-a", name: "alpha", agents: [] });
    backend.failPinLoadFor.add("p-a");
    await mountApp();
    await fireEvent.click(await screen.findByText("alpha"));

    const banner = await screen.findByTestId("banner-pins-load-failed");
    expect(banner).toHaveTextContent("pins file unreadable");
    backend.failPinLoadFor.delete("p-a");
    await fireEvent.click(screen.getByTestId("banner-pins-load-failed-action"));
    await waitFor(() =>
      expect(screen.queryByTestId("banner-pins-load-failed")).not.toBeInTheDocument(),
    );
  });

  it("surfaces a failed pin mutation outside the Pins sidebar", async () => {
    seedProject({
      projectId: "p-a",
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await fireEvent.click(await screen.findByText("alpha"));
    const pins = await import("$lib/state/messagePins.svelte");
    await waitFor(() => expect(pins.pinsLoaded("p-a")).toBe(true));
    backend.failPinSaveFor.add("p-a");

    pins.setStoredPinPinned("p-a", "user:send:message-a", true);

    const banner = await screen.findByTestId("banner-pins-save-failed");
    expect(banner).toHaveTextContent("pins file unwritable");
    await fireEvent.click(screen.getByTestId("banner-pins-save-failed-dismiss"));
    expect(screen.queryByTestId("banner-pins-save-failed")).not.toBeInTheDocument();
  });

  it("automatically migrates a live send pin when hydration identity arrives", async () => {
    const sendId = "send-live";
    const alias = `agent:send:${sendId}:ag-1`;
    const canonical = "agent:hydration:ag-1:hydration-live";
    backend.pins.set("p-a", [{ key: alias, pinned_at: "2026-08-07T12:00:00Z" }]);
    seedProject({
      projectId: "p-a",
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await fireEvent.click(await screen.findByText("alpha"));
    const pins = await import("$lib/state/messagePins.svelte");
    await waitFor(() => expect(pins.pinsLoaded("p-a")).toBe(true));
    await waitFor(() => expect(listenCallbacks.has("agent:ag-1")).toBe(true));

    const turnId = "turn-live";
    fireTo("agent:ag-1", {
      type: "turn_start",
      turn_id: turnId,
      message_id: "message-live",
      send_id: sendId,
      started_at: "2026-05-20T00:00:00Z",
    });
    fireTo("agent:ag-1", {
      type: "content_chunk",
      turn_id: turnId,
      kind: "text",
      text: "live response",
    });
    await waitFor(() =>
      expect(screen.getByTestId("unified-transcript")).toHaveTextContent("live response"),
    );
    expect(backend.pins.get("p-a")?.map((pin) => pin.key)).toEqual([alias]);

    fireTo("agent:ag-1", {
      type: "turn_identity",
      turn_id: turnId,
      hydration_key: "hydration-live",
    });

    await waitFor(() =>
      expect(backend.pins.get("p-a")?.map((pin) => pin.key)).toEqual([canonical]),
    );
    expect(
      invokeMock.mock.calls.filter(([command]) => command === "migrate_message_pin"),
    ).toHaveLength(1);
  });

  it("does not migrate a send pin derived from positional correlation", async () => {
    const alias = "agent:send:send-positional:ag-1";
    backend.pins.set("p-a", [{ key: alias, pinned_at: "2026-08-07T12:00:00Z" }]);
    seedProject({
      projectId: "p-a",
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
      conversation: {
        items: [
          {
            kind: "user_message",
            id: "send-positional",
            send_id: "send-positional",
            agent_ids: ["ag-1"],
            text: "historical prompt",
            at: "2026-05-20T00:00:00Z",
          },
          {
            kind: "agent_turn",
            turn_id: "turn-positional",
            agent_id: "ag-1",
            send_id: "send-positional",
            send_correlation: "positional",
            started_at: "2026-05-20T00:00:00Z",
            ended_at: "2026-05-20T00:00:01Z",
            status: "complete",
            items: [{ item_kind: "text", kind: "text", text: "historical response" }],
            usage: null,
            hydration_key: "hydration-positional",
          },
        ],
        agents: [
          {
            agent_id: "ag-1",
            meta: null,
            last_rate_limit: null,
            warnings: [],
            load_error: null,
          },
        ],
      },
    });
    await mountApp();
    await fireEvent.click(await screen.findByText("alpha"));
    const pins = await import("$lib/state/messagePins.svelte");
    await waitFor(() => expect(pins.pinsLoaded("p-a")).toBe(true));
    await waitFor(() =>
      expect(screen.getByTestId("unified-transcript")).toHaveTextContent("historical response"),
    );
    await tick();

    expect(backend.pins.get("p-a")?.map((pin) => pin.key)).toEqual([alias]);
    expect(invokeMock.mock.calls.some(([command]) => command === "migrate_message_pin")).toBe(
      false,
    );
  });

  it("inverts compact mode from the header (default compact → expand)", async () => {
    seedProject({
      projectId: "p-a",
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    const btn = await screen.findByTestId("transcript-compact-toggle");
    // Compact is on by default, so the action offered is "Expand transcript".
    expect(btn).toHaveAttribute("aria-label", "Expand transcript");

    await fireEvent.click(btn);
    await waitFor(() =>
      expect(screen.getByTestId("transcript-compact-toggle")).toHaveAttribute(
        "aria-label",
        "Compact transcript",
      ),
    );
  });

  it("covers the transcript with a busy overlay while expand/collapse re-renders", async () => {
    seedProject({
      projectId: "p-a",
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    const btn = await screen.findByTestId("transcript-compact-toggle");
    // The overlay lives beside the transcript pane, which mounts only after
    // activation resolves — toggling before that would have nothing to cover.
    await waitFor(() => expect(screen.getByTestId("unified-transcript")).toBeInTheDocument());

    // Dispatch synchronously and flush before yielding to the event loop —
    // the overlay's whole lifetime fits inside one await chain in jsdom, so
    // the transient "up" phase is only observable via flushSync.
    const clicked = fireEvent.click(btn);
    flushSync();
    // The overlay is up immediately — the mutation itself is deferred behind
    // rAFs so the blur+spinner can paint before the heavy re-render blocks.
    expect(screen.getByTestId("transcript-busy-overlay")).toBeInTheDocument();
    expect(
      screen.getByTestId("transcript-busy-overlay").querySelector(".animate-spin"),
    ).not.toBeNull();
    await clicked;

    // It comes down once the re-render has flushed, with the mode flipped.
    await waitFor(() => expect(screen.queryByTestId("transcript-busy-overlay")).toBeNull());
    expect(screen.getByTestId("transcript-compact-toggle")).toHaveAttribute(
      "aria-label",
      "Compact transcript",
    );
  });

  it("reads as a reset when manual overrides exist and clears them on click", async () => {
    seedProject({
      projectId: "p-a",
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await screen.findByTestId("transcript-compact-toggle");

    const tp = await import("$lib/state/transcriptPreview.svelte");
    tp.toggleKey("p-a", "agent:x", false); // a manual per-unit override
    await waitFor(() =>
      expect(screen.getByTestId("transcript-compact-toggle")).toHaveAttribute(
        "aria-label",
        "Reset compact transcript",
      ),
    );

    await fireEvent.click(screen.getByTestId("transcript-compact-toggle"));
    // Reset → overrides cleared and compact stays enabled, so the action returns
    // to "Expand transcript".
    await waitFor(() =>
      expect(screen.getByTestId("transcript-compact-toggle")).toHaveAttribute(
        "aria-label",
        "Expand transcript",
      ),
    );
    expect(tp.hasOverrides("p-a")).toBe(false);
  });

  it("keeps compact state per project (header reflects the active project)", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [agent({ id: "ag-2", project_id: "p-b", name: "helper" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getAllByTestId("project-row").length).toBe(2));

    // Turn compact off for alpha.
    await fireEvent.click(screen.getByText("alpha"));
    await fireEvent.click(await screen.findByTestId("transcript-compact-toggle"));
    await waitFor(() =>
      expect(screen.getByTestId("transcript-compact-toggle")).toHaveAttribute(
        "aria-label",
        "Compact transcript",
      ),
    );

    // beta is untouched → still default-on ("Expand transcript").
    await fireEvent.click(screen.getByText("beta"));
    await waitFor(() =>
      expect(screen.getByTestId("transcript-compact-toggle")).toHaveAttribute(
        "aria-label",
        "Expand transcript",
      ),
    );

    // Back to alpha → its own off state is remembered.
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() =>
      expect(screen.getByTestId("transcript-compact-toggle")).toHaveAttribute(
        "aria-label",
        "Compact transcript",
      ),
    );
  });

  it("settings button toggles settings without changing the selected project", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    expect(screen.getByTestId("project-row")).toHaveAttribute("data-active", "true");
    await fireEvent.input(screen.getByRole("textbox", { name: "Search projects" }), {
      target: { value: "alpha" },
    });

    await fireEvent.click(
      within(screen.getByTestId("projects-sidebar")).getByTestId("settings-button"),
    );
    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
    expect(screen.getByTestId("projects-sidebar")).not.toBeVisible();
    expect(screen.getByTestId("project-row")).toHaveAttribute("data-active", "true");
    expect(screen.getByTestId("settings-sidebar")).toBeVisible();
    expect(screen.getByText("Theme")).toBeInTheDocument();
    expect(screen.getByText("Shortcuts")).not.toBeVisible();
    const settingsNav = within(screen.getByRole("navigation", { name: "Settings categories" }));
    await fireEvent.click(settingsNav.getByRole("button", { name: "Notifications" }));
    expect(screen.getByTestId("notify-toggle")).toBeVisible();
    expect(screen.getByText("Theme")).not.toBeVisible();
    expect(settingsNav.getByRole("button", { name: "Notifications" })).toHaveAttribute(
      "aria-current",
      "page",
    );

    await fireEvent.click(screen.getByTestId("settings-back"));
    await waitFor(() => expect(screen.queryByTestId("settings-view")).not.toBeInTheDocument());
    expect(screen.getByTestId("compose-textarea")).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Search projects" })).toHaveValue("alpha");

    await fireEvent.click(
      within(screen.getByTestId("projects-sidebar")).getByTestId("settings-button"),
    );
    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Notifications");
    await fireEvent.click(screen.getByTestId("settings-close"));
    await waitFor(() => expect(screen.queryByTestId("settings-view")).not.toBeInTheDocument());
    expect(screen.getByTestId("project-row")).toHaveAttribute("data-active", "true");
    expect(screen.getByTestId("compose-textarea")).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Search projects" })).toHaveValue("alpha");
  });

  it("settings navigation exposes the current page and a named return action", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    const settingsBtn = within(screen.getByTestId("projects-sidebar")).getByTestId(
      "settings-button",
    );
    expect(settingsBtn).toHaveAttribute("aria-label", "Open settings");

    await fireEvent.click(settingsBtn);
    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "General" })).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("button", { name: "Back to projects" })).toBeVisible();

    await fireEvent.click(screen.getByTestId("settings-back"));
    await waitFor(() => expect(screen.queryByTestId("settings-view")).not.toBeInTheDocument());
    expect(screen.getByTestId("settings-button")).toHaveAttribute("aria-label", "Open settings");
  });

  it("settings is reachable from the title bar when the projects sidebar is collapsed", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    // Collapse the sidebar — the settings button moves to the center title bar.
    const sidebar = screen.getByTestId("projects-sidebar");
    await fireEvent.click(within(sidebar).getByTestId("projects-sidebar-toggle"));
    await waitFor(() => expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument());

    // Settings button is now in the title bar with the correct closed-state label.
    const titleBarBtn = screen.getByTestId("settings-button");
    expect(titleBarBtn).toHaveAttribute("aria-label", "Open settings");

    // Opening and closing works from the title bar.
    await fireEvent.click(titleBarBtn);
    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
    expect(screen.getByTestId("settings-sidebar")).toBeVisible();
    expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("settings-back"));
    await waitFor(() => expect(screen.queryByTestId("settings-view")).not.toBeInTheDocument());
    expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument();
    expect(screen.getByTestId("settings-button")).toHaveAttribute("aria-label", "Open settings");
  });

  // --- the Update button ---

  /// The Update buttons a person can see, so a copy inside the sidebar that
  /// Settings hides does not count.
  function visibleUpdateButtons(): HTMLElement[] {
    return screen.queryAllByTestId("update-button").filter((el) => el.closest("[hidden]") === null);
  }

  it("shows the Update button just left of the settings button in the sidebar header, and in the title bar once the sidebar collapses", async () => {
    backend.updateState = { type: "ready", version: "1.2.0", install_error: null };
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    const sidebar = screen.getByTestId("projects-sidebar");
    const inHeader = await within(sidebar).findByTestId("update-button");
    expect(inHeader.nextElementSibling).toBe(within(sidebar).getByTestId("settings-button"));
    expect(visibleUpdateButtons()).toEqual([inHeader]);

    await fireEvent.click(within(sidebar).getByTestId("projects-sidebar-toggle"));
    await waitFor(() => expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument());

    expect(visibleUpdateButtons()).toHaveLength(1);
  });

  it("shows the Update button in the title bar on the welcome screen with no projects", async () => {
    backend.updateState = { type: "ready", version: "1.2.0", install_error: null };
    await mountApp();
    expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument();

    await waitFor(() => expect(visibleUpdateButtons()).toHaveLength(1));
    expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument();
  });

  it("shows the Update button in the Git view's title bar, and none while Settings is open", async () => {
    backend.updateState = { type: "ready", version: "1.2.0", install_error: null };
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(visibleUpdateButtons()).toHaveLength(1));

    await fireEvent.click(screen.getByTestId("view-toggle-git"));
    await waitFor(() => expect(screen.getByTestId("git-view")).toBeInTheDocument());
    expect(visibleUpdateButtons()).toHaveLength(1);

    // The Git view has no settings button.
    await fireEvent.keyDown(window, { key: ",", metaKey: true });
    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
    expect(visibleUpdateButtons()).toHaveLength(0);
  });

  it("shows no Update button outside the row while Settings is open over the projects view", async () => {
    backend.updateState = { type: "ready", version: "1.2.0", install_error: null };
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(visibleUpdateButtons()).toHaveLength(1));

    await fireEvent.click(
      within(screen.getByTestId("projects-sidebar")).getByTestId("settings-button"),
    );
    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());

    expect(visibleUpdateButtons()).toHaveLength(0);
  });

  it("opens Settings at the update row when the button reports a reinstall is needed", async () => {
    backend.updateState = { type: "reinstall_needed", message: "moved" };
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(visibleUpdateButtons()).toHaveLength(1));
    const settingsNav = async (): Promise<void> => {
      await fireEvent.click(
        within(screen.getByTestId("projects-sidebar")).getByTestId("settings-button"),
      );
      await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
      await fireEvent.click(
        within(screen.getByRole("navigation", { name: "Settings categories" })).getByRole(
          "button",
          { name: "Notifications" },
        ),
      );
      await fireEvent.click(screen.getByTestId("settings-close"));
      await waitFor(() => expect(screen.queryByTestId("settings-view")).not.toBeInTheDocument());
    };
    // Leave Settings on another section, so the button has to choose General.
    await settingsNav();

    await fireEvent.click(visibleUpdateButtons()[0]!);

    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
    expect(screen.getByTestId("settings-panel-general")).toBeVisible();
    expect(screen.getByTestId("update-settings")).toHaveAttribute("data-state", "reinstall_needed");
  });

  it("global shortcuts toggle sidebars and open settings", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    await fireEvent.keyDown(window, { key: "b", metaKey: true });
    await waitFor(() => expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument());
    await fireEvent.keyDown(window, { key: "b", metaKey: true });
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    expect(screen.getByTestId("project-row")).toHaveAttribute("data-active", "true");

    await fireEvent.keyDown(window, { key: "B", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.queryByTestId("sidebar")).not.toBeInTheDocument());
    await fireEvent.keyDown(window, { key: "B", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());

    await fireEvent.keyDown(window, { key: ",", metaKey: true });
    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
    expect(screen.getByTestId("projects-sidebar")).not.toBeVisible();
    expect(screen.getByTestId("project-row")).toHaveAttribute("data-active", "true");
    expect(screen.getByTestId("settings-sidebar")).toBeVisible();

    await fireEvent.keyDown(window, { key: ",", metaKey: true });
    await waitFor(() => expect(screen.queryByTestId("settings-view")).not.toBeInTheDocument());
    expect(screen.getByTestId("compose-textarea")).toBeInTheDocument();
  });

  it("adds an empty pane from the app header", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("app-pane-add")).toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("app-pane-add"));

    const layout = panes.layoutFor("p-a", ["ag-1", "ag-2"]);
    expect(layout.panes).toHaveLength(2);
    expect(layout.panes[1]!.members).toEqual([]);
  });

  it("⌘F opens the transcript navigator, and the palette exposes it", async () => {
    const jump = await import("$lib/state/transcriptJump.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "alice" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() =>
      expect(screen.getByTestId("transcript-navigator-toggle")).toBeInTheDocument(),
    );

    await fireEvent.keyDown(window, { key: "f", metaKey: true });
    await waitFor(() => expect(jump.navigatorState.open).toBe(true));
    // ⌘F toggles back closed.
    await fireEvent.keyDown(window, { key: "f", metaKey: true });
    await waitFor(() => expect(jump.navigatorState.open).toBe(false));

    // The command palette lists "Find message…" and running it opens the navigator.
    await fireEvent.keyDown(window, { key: "p", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("command-palette")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("command-option-project.find-message"));
    expect(jump.navigatorState.open).toBe(true);
  });

  it("closes the navigator when its transcript context goes away (switching to Git)", async () => {
    const jump = await import("$lib/state/transcriptJump.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "alice" })],
    });
    backend.trackedRepos = [
      {
        repo: {
          root: DIR_A,
          name: "alpha-repo",
          default_branch: "main",
          available: true,
          is_bare: false,
          last_commit_at: null,
          local_branches: [],
          remote_branches: [],
          detached_worktrees: [],
        },
        linked_projects: {},
      } satisfies RepoListing,
    ];
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() =>
      expect(screen.getByTestId("transcript-navigator-toggle")).toBeInTheDocument(),
    );

    await fireEvent.keyDown(window, { key: "f", metaKey: true });
    await waitFor(() => expect(jump.navigatorState.open).toBe(true));

    // Switch to the Git view by clicking the toggle (a pointer path — the
    // keyboard is deliberately swallowed while the navigator owns it). The
    // navigator's owning component unmounts; the global open flag must not
    // survive it, or it would keep swallowing shortcuts and resurrect on return.
    await fireEvent.click(screen.getByTestId("view-toggle-git"));
    await waitFor(() => expect(jump.navigatorState.open).toBe(false));
  });

  it("narrows pane one to the compose-selected agents on the first split, leaving the rest unassigned", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
        agent({ id: "ag-3", project_id: "p-a", name: "carol" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("app-pane-add")).toBeInTheDocument());

    selection.setRecipients("p-a", ["ag-1", "ag-3"]);
    await fireEvent.click(screen.getByTestId("app-pane-add"));

    const roster = ["ag-1", "ag-2", "ag-3"];
    const layout = panes.layoutFor("p-a", roster);
    expect(layout.panes).toHaveLength(2);
    expect(layout.panes[0]!.members).toEqual(["ag-1", "ag-3"]);
    expect(layout.panes[1]!.members).toEqual([]);
    expect(panes.unassignedAgentIds("p-a", roster)).toEqual(["ag-2"]);
    // The compose selection itself is untouched.
    expect(selection.selectionFor("p-a")).toEqual(["ag-1", "ag-3"]);
  });

  it("shows every pane in the header regardless of pane membership or eye-hidden agents", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("app-pane-add")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    const pane1 = panes.layoutFor("p-a", roster).panes[0]!.id;
    const pane2 = panes.createEmptyPane("p-a", roster);
    panes.toggleAgentHidden("p-a", roster, "ag-1");
    panes.toggleAgentHidden("p-a", roster, "ag-2");

    await waitFor(() => expect(screen.getAllByTestId("app-pane-tab")).toHaveLength(2));
    expect(panes.layoutFor("p-a", roster).panes.find((pane) => pane.id === pane2)?.members).toEqual(
      [],
    );
    expect(paneChipById(pane1)).toHaveAttribute("data-pane-state", "visible");
    expect(paneChipById(pane2)).toHaveAttribute("data-pane-state", "visible");
    expect(paneChipById(pane1)).toHaveAttribute("aria-label", "Pane 1 — visible. Click to select.");
    expect(paneChipById(pane2)).toHaveAttribute(
      "aria-label",
      "Pane 2 — visible. No agents assigned; selection unavailable.",
    );
    expect(paneChipById(pane1)).not.toHaveClass("bg-focus-soft", "hover:bg-focus");
    expect(paneChipById(pane2)).toHaveAttribute("aria-disabled", "true");
    selection.setRecipients("p-a", ["ag-1"]);
    await fireEvent.click(paneChipById(pane2));
    expect(selection.selectionFor("p-a")).toEqual(["ag-1"]);
  });

  it("shows a formerly minimized pane as visible after maximizing it", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("app-pane-add")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    const pane1 = panes.layoutFor("p-a", roster).panes[0]!.id;
    const pane2 = panes.moveAgentToNewPane("p-a", roster, "ag-2");
    panes.minimizePane("p-a", roster, pane2);
    panes.maximizePane("p-a", roster, pane2);

    await waitFor(() => expect(paneChipById(pane2)).toHaveAttribute("data-pane-state", "visible"));
    expect(panes.layoutFor("p-a", roster).minimized).not.toContain(pane2);
    expect(paneChipById(pane1)).toHaveAttribute("data-pane-state", "behind_maximized");
    expect(screen.queryByTestId("app-pane-restore-all")).not.toBeInTheDocument();
  });

  it("restores and switches minimized panes from the app header", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const state = await import("$lib/state/index.svelte");
    const recipients = await import("$lib/state/recipientSelection.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("app-pane-add")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    const pane2 = panes.moveAgentToNewPane("p-a", roster, "ag-2");
    state.runtimes["ag-2"] = {
      ...(state.runtimes["ag-2"] ?? {
        agent_id: "ag-2",
        run_status: "idle",
        hydration_status: "complete",
        pending_sends: [],
      }),
      run_status: "starting",
      pending_sends: [{ send_id: "send-bob", user_turn_id: "user-bob" }],
    };
    panes.minimizePane("p-a", roster, pane2);
    await waitFor(() => expect(screen.getAllByTestId("app-pane-tab")).toHaveLength(2));
    const pane1 = panes.layoutFor("p-a", roster).panes[0]!.id;
    expect(paneChipById(pane1)).toHaveAttribute("data-pane-state", "visible");
    expect(paneChipById(pane2)).toHaveAttribute("data-pane-state", "minimized");
    expect(paneChipById(pane2)).toHaveTextContent(/^Pane 2$/);
    expect(paneChipById(pane2)).toHaveAttribute(
      "aria-label",
      "Pane 2 — minimized. Agents are working. Click to open.",
    );
    expect(
      within(paneChipById(pane2)).getByRole("status", {
        name: "Pane 2 has running agents",
      }),
    ).toBeInTheDocument();

    state.runtimes["ag-2"] = {
      ...state.runtimes["ag-2"]!,
      run_status: "idle",
      pending_sends: [],
    };
    await waitFor(() =>
      expect(
        within(paneChipById(pane2)).getByRole("status", {
          name: "Pane 2 activity ended",
        }),
      ).toBeInTheDocument(),
    );
    expect(paneChipById(pane2)).toHaveAttribute(
      "aria-label",
      "Pane 2 — minimized. Agents finished while hidden. Click to open.",
    );

    await fireEvent.click(paneChipById(pane2));
    // Revealing a pane is deferred behind the transcript-busy spinner (two
    // animation frames), so poll for the layout change rather than asserting
    // synchronously right after the click.
    await waitFor(() => expect(panes.layoutFor("p-a", roster).minimized).toEqual([]));
    expect(paneChipById(pane1)).toHaveAttribute("data-pane-state", "visible");
    expect(paneChipById(pane2)).toHaveAttribute("data-pane-state", "visible");

    recipients.setRecipients("p-a", ["ag-2"]);
    await fireEvent.click(paneChipById(pane1));
    expect(recipients.selectionFor("p-a")).toEqual(["ag-1"]);
    await expectComposeFocused();

    panes.maximizePane("p-a", roster, pane1);
    await waitFor(() => expect(paneChipById(pane2)).toHaveTextContent(/^Pane 2$/));
    expect(paneChipById(pane1)).toHaveAttribute("data-pane-state", "visible");
    expect(paneChipById(pane2)).toHaveAttribute("data-pane-state", "behind_maximized");
    expect(
      within(paneChipById(pane2)).queryByRole("status", {
        name: "Pane 2 activity ended",
      }),
    ).not.toBeInTheDocument();
    await fireEvent.click(paneChipById(pane2));
    await waitFor(() => {
      expect(panes.layoutFor("p-a", roster).maximized).toBe(pane2);
      expect(recipients.selectionFor("p-a")).toEqual(["ag-2"]);
    });
    expect(paneChipById(pane1)).toHaveAttribute("data-pane-state", "behind_maximized");
    expect(paneChipById(pane2)).toHaveAttribute("data-pane-state", "visible");

    panes.maximizePane("p-a", roster, pane2);
    await waitFor(() => expect(paneChipById(pane1)).toHaveTextContent("Pane 1"));
    await fireEvent.click(paneChipById(pane1));
    await waitFor(() => {
      expect(panes.layoutFor("p-a", roster).maximized).toBe(
        panes.layoutFor("p-a", roster).panes[0]!.id,
      );
      expect(recipients.selectionFor("p-a")).toEqual(["ag-1"]);
    });

    expect(screen.queryByTestId("app-pane-restore-all")).not.toBeInTheDocument();
    await fireEvent.click(screen.getByTestId("pane-maximize"));
    // Maximize/restore is deferred behind the busy spinner — poll for the result.
    await waitFor(() => expect(panes.layoutFor("p-a", roster).maximized).toBeNull());
  });

  it("does not corrupt the original project's pane layout when the user switches project before the deferred reveal runs", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const ws = await import("$lib/state/workspace.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [
        agent({ id: "ag-3", project_id: "p-b", name: "carol" }),
        agent({ id: "ag-4", project_id: "p-b", name: "dave" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(within(projectRowByName("alpha")).getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("app-pane-add")).toBeInTheDocument());

    // Park ag-2 in its own pane and minimize it, so project A has a non-default
    // layout (ag-2 lives in pane 2) that corruption would be visible against.
    const rosterA = ["ag-1", "ag-2"];
    const pane2 = panes.moveAgentToNewPane("p-a", rosterA, "ag-2");
    panes.minimizePane("p-a", rosterA, pane2);
    await waitFor(() =>
      expect(paneChipById(pane2)).toHaveAttribute("data-pane-state", "minimized"),
    );

    // Clicking the tab schedules the reveal behind the spinner's two animation
    // frames. Synchronously switch to project B before those frames fire (no
    // awaited gap, so no timer can run in between): `activateProject` sets the
    // active project id synchronously. When the deferred action lands, B is
    // active. Under the bug, the closure read the live roster (B's) and
    // `reconcileLayout` would prune ag-2 from A's pane and persist the loss.
    fireEvent.click(paneChipById(pane2));
    void ws.activateProject("p-b");
    expect(ws.selection.activeProjectId).toBe("p-b");

    // Advance well past the reveal's two deferred frames so its action has run
    // (and, per the guard, been dropped) before asserting.
    for (let i = 0; i < 4; i++) await new Promise(requestAnimationFrame);

    // A's saved layout is untouched: ag-2 still belongs to pane 2 (the captured
    // roster prevented the prune) and pane 2 is still minimized (the staleness
    // guard dropped the now-irrelevant reveal).
    const layoutA = panes.layoutFor("p-a", rosterA);
    expect(layoutA.panes.find((p) => p.id === pane2)?.members).toEqual(["ag-2"]);
    expect(layoutA.minimized).toContain(pane2);
  });

  it("dragging a pane tab saves the new order through the app", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    panes._testing.reset();
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    const pane2 = panes.moveAgentToNewPane("p-a", roster, "ag-2");
    const pane1 = panes.layoutFor("p-a", roster).panes[0]!.id;
    await waitFor(() => expect(paneChipById(pane2)).toBeInTheDocument());
    const strip = screen.getByTestId("app-pane-tab-strip");
    vi.spyOn(strip, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 200, 26));
    vi.spyOn(paneChipById(pane1), "getBoundingClientRect").mockReturnValue(
      new DOMRect(0, 0, 80, 26),
    );
    vi.spyOn(paneChipById(pane2), "getBoundingClientRect").mockReturnValue(
      new DOMRect(84, 0, 80, 26),
    );

    const pointer = (type: string, x: number): PointerEvent =>
      new PointerEvent(type, {
        bubbles: true,
        button: 0,
        buttons: type === "pointerup" ? 0 : 1,
        pointerId: 1,
        clientX: x,
        clientY: 13,
      });
    paneChipById(pane2).dispatchEvent(pointer("pointerdown", 124));
    window.dispatchEvent(pointer("pointermove", 20));
    window.dispatchEvent(pointer("pointerup", 20));

    await waitFor(() =>
      expect(panes.layoutFor("p-a", roster).panes.map((pane) => pane.id)).toEqual([pane2, pane1]),
    );
    const saved = JSON.parse(localStorage.getItem("switchboard-transcript-panes")!) as {
      projects: Record<string, { panes: { id: string }[] }>;
    };
    expect(saved.projects["p-a"]!.panes.map((pane) => pane.id)).toEqual([pane2, pane1]);
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
  });

  it("opening a hidden pane tab checks live maximized state, not the click-time snapshot", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
        agent({ id: "ag-3", project_id: "p-a", name: "carol" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2", "ag-3"];
    const pane2 = panes.moveAgentToNewPane("p-a", roster, "ag-2"); // pane 1: alice, pane 2: bob
    panes.moveAgentToNewPane("p-a", roster, "ag-3"); // pane 3: carol
    panes.minimizePane("p-a", roster, pane2); // pane 2 hidden; nothing maximized yet
    selection.setRecipients("p-a", ["ag-3"]);
    await waitFor(() =>
      expect(paneChipById(pane2)).toHaveAttribute("data-pane-state", "minimized"),
    );

    // Click bob's hidden tab: the reveal is queued behind the busy spinner.
    // At this exact moment nothing is maximized.
    fireEvent.click(paneChipById(pane2));
    // A same-project gesture maximizes pane 3 while the reveal is still
    // pending — the click-time snapshot said "nothing maximized", but by the
    // time the deferred callback runs, it should see live state instead.
    const pane3 = panes.layoutFor("p-a", roster).panes[2]!.id;
    panes.maximizePane("p-a", roster, pane3);

    // Once the deferred reveal lands, pane 2 replaces pane 3 as the maximized
    // pane (revealing while maximized always takes over the focused view),
    // and bob is targeted — the live maximized state at execution time, not
    // "nothing was maximized when I clicked", decides whether targeting
    // follows the reveal.
    await waitFor(() => expect(panes.layoutFor("p-a", roster).maximized).toBe(pane2));
    expect(selection.selectionFor("p-a")).toEqual(["ag-2"]);

    panes._testing.reset();
    selection._testing.reset();
  });

  it("opening a hidden pane tab is refused while a send is rendering", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    const pane2 = panes.moveAgentToNewPane("p-a", roster, "ag-2"); // pane 1: alice, pane 2: bob
    const pane1 = panes.layoutFor("p-a", roster).panes[0]!.id;
    panes.maximizePane("p-a", roster, pane1); // pane 2 is hidden behind the maximize
    selection.setRecipients("p-a", ["ag-1"]);
    await waitFor(() =>
      expect(paneChipById(pane2)).toHaveAttribute("data-pane-state", "behind_maximized"),
    );

    // Locked: opening bob's hidden tab would both swap the maximized view to
    // it and retarget the compose selection — the gesture is atomic under the
    // prompt-render lock, so a refused retarget must not reveal either.
    const ops = await import("$lib/state/composeOperations.svelte");
    const blockingOp = ops.beginOperation("p-a", { kind: "prompt_send" })!;
    await fireEvent.click(paneChipById(pane2));
    await waitFor(() => expect(screen.queryByTestId("transcript-busy-overlay")).toBeNull());
    expect(panes.layoutFor("p-a", roster).maximized).toBe(pane1);
    expect(selection.selectionFor("p-a")).toEqual(["ag-1"]);

    // Unlocked: the same click retargets and reveals.
    ops.finishOperation("p-a", blockingOp);
    await fireEvent.click(paneChipById(pane2));
    await waitFor(() => expect(panes.layoutFor("p-a", roster).maximized).toBe(pane2));
    expect(selection.selectionFor("p-a")).toEqual(["ag-2"]);

    panes._testing.reset();
    selection._testing.reset();
  });

  it("keeps pane tab completion markers across project switches", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const state = await import("$lib/state/index.svelte");
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    seedProject({
      projectId: "p-b",
      directory: DIR_B,
      name: "beta",
      agents: [agent({ id: "ag-3", project_id: "p-b", name: "beta-agent" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(within(projectRowByName("alpha")).getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("app-pane-add")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    const pane2 = panes.moveAgentToNewPane("p-a", roster, "ag-2");
    state.runtimes["ag-2"] = {
      ...(state.runtimes["ag-2"] ?? {
        agent_id: "ag-2",
        run_status: "idle",
        hydration_status: "complete",
        pending_sends: [],
      }),
      run_status: "starting",
      pending_sends: [{ send_id: "send-bob", user_turn_id: "user-bob" }],
    };
    panes.minimizePane("p-a", roster, pane2);
    await waitFor(() =>
      expect(
        within(paneChipById(pane2)).getByRole("status", {
          name: "Pane 2 has running agents",
        }),
      ).toBeInTheDocument(),
    );

    await fireEvent.click(within(projectRowByName("beta")).getByText("beta"));
    await waitFor(() =>
      expect(
        screen
          .queryAllByTestId("app-pane-tab")
          .some((chip) => chip.getAttribute("data-pane-id") === pane2),
      ).toBe(false),
    );
    state.runtimes["ag-2"] = {
      ...state.runtimes["ag-2"]!,
      run_status: "idle",
      pending_sends: [],
    };

    await fireEvent.click(within(projectRowByName("alpha")).getByText("alpha"));
    await waitFor(() =>
      expect(
        within(paneChipById(pane2)).getByRole("status", {
          name: "Pane 2 activity ended",
        }),
      ).toBeInTheDocument(),
    );
  });

  it("⌘⌥1..N targets pane N once split, and is inert with a single pane", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();

    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];

    // Single pane: the chord is inert (no pane to disambiguate).
    selection.setRecipients("p-a", ["ag-1"]);
    await fireEvent.keyDown(window, { key: "1", code: "Digit1", metaKey: true, altKey: true });
    expect(selection.selectionFor("p-a")).toEqual(["ag-1"]);

    // Split, then ⌘⌥2 targets the new pane and ⌘⌥1 the leftmost — full
    // replace semantics, same meaning as Cmd+clicking the pane.
    panes.moveAgentToNewPane("p-a", roster, "ag-2");
    await fireEvent.keyDown(window, { key: "2", code: "Digit2", metaKey: true, altKey: true });
    expect(selection.selectionFor("p-a")).toEqual(["ag-2"]);
    await fireEvent.keyDown(window, { key: "1", code: "Digit1", metaKey: true, altKey: true });
    expect(selection.selectionFor("p-a")).toEqual(["ag-1"]);

    // ⌘1 (no Alt) stays the per-agent chip toggle — no collision: it toggles
    // alice out of the set rather than re-targeting a pane.
    await fireEvent.keyDown(window, { key: "1", metaKey: true });
    expect(selection.selectionFor("p-a")).toEqual([]);

    // An empty pane keeps its positional number but is not a send target:
    // ⌘⌥N on it is a no-op rather than clearing the recipient set.
    const pane1 = panes.layoutFor("p-a", roster).panes[0]!.id;
    panes.moveAgentToPane("p-a", roster, "ag-2", pane1); // empties pane 2
    selection.setRecipients("p-a", ["ag-1"]);
    await fireEvent.keyDown(window, { key: "2", code: "Digit2", metaKey: true, altKey: true });
    expect(selection.selectionFor("p-a")).toEqual(["ag-1"]);

    panes._testing.reset();
    selection._testing.reset();
  });

  it("⌘⇧[ / ⌘⇧] cycle the targeted pane by position", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    panes.moveAgentToNewPane("p-a", roster, "ag-2"); // pane 1: alice, pane 2: bob
    selection.setRecipients("p-a", ["ag-1"]);
    flushSync();
    const setItemSpy = vi.spyOn(Storage.prototype, "setItem");

    // ⌘⇧] → next pane (bob); again wraps back to alice. `code`, not `key`
    // (Shift+bracket produces "{"/"}"). Both panes are already visible, so
    // cycling must not rewrite the pane-layout store and invalidate the long
    // transcript trees beneath it.
    await fireEvent.keyDown(window, {
      key: "}",
      code: "BracketRight",
      metaKey: true,
      shiftKey: true,
    });
    expect(selection.selectionFor("p-a")).toEqual(["ag-2"]);
    expect(setItemSpy.mock.calls.some(([key]) => key === "switchboard-transcript-panes")).toBe(
      false,
    );
    await fireEvent.keyDown(window, {
      key: "}",
      code: "BracketRight",
      metaKey: true,
      shiftKey: true,
    });
    expect(selection.selectionFor("p-a")).toEqual(["ag-1"]);

    // ⌘⇧[ → previous pane (wraps from alice to bob).
    await fireEvent.keyDown(window, {
      key: "{",
      code: "BracketLeft",
      metaKey: true,
      shiftKey: true,
    });
    expect(selection.selectionFor("p-a")).toEqual(["ag-2"]);

    setItemSpy.mockRestore();
    panes._testing.reset();
    selection._testing.reset();
  });

  it("cycles panes from the command palette", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    panes.moveAgentToNewPane("p-a", roster, "ag-2");
    selection.setRecipients("p-a", ["ag-1"]);

    await fireEvent.keyDown(window, { key: "P", code: "KeyP", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("command-palette")).toBeInTheDocument());
    await fireEvent.input(screen.getByTestId("command-palette-search"), {
      target: { value: "next pane" },
    });
    await fireEvent.click(screen.getByTestId("command-option-project.next-pane"));
    expect(selection.selectionFor("p-a")).toEqual(["ag-2"]);

    await fireEvent.keyDown(window, { key: "P", code: "KeyP", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("command-palette")).toBeInTheDocument());
    await fireEvent.input(screen.getByTestId("command-palette-search"), {
      target: { value: "previous pane" },
    });
    await fireEvent.click(screen.getByTestId("command-option-project.previous-pane"));
    expect(selection.selectionFor("p-a")).toEqual(["ag-1"]);

    panes._testing.reset();
    selection._testing.reset();
  });

  it("⌘⇧] shows the transcript spinner when cycling onto a hidden pane", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    panes.moveAgentToNewPane("p-a", roster, "ag-2"); // pane 1: alice, pane 2: bob
    const pane2 = panes.layoutFor("p-a", roster).panes[1]!.id;
    // Maximize pane 1 → pane 2 is hidden, so cycling onto it remounts the
    // transcript and should show the busy spinner (the reported bug: it didn't).
    panes.maximizePane("p-a", roster, panes.layoutFor("p-a", roster).panes[0]!.id);

    await fireEvent.keyDown(window, {
      key: "}",
      code: "BracketRight",
      metaKey: true,
      shiftKey: true,
    });

    // Spinner shows up front, before the deferred reveal runs.
    expect(screen.getByTestId("transcript-busy-overlay")).toBeInTheDocument();

    // Then the cycle applies: pane 2 is targeted + re-maximized, overlay clears.
    await waitFor(() => expect(selection.selectionFor("p-a")).toEqual(["ag-2"]));
    expect(panes.layoutFor("p-a", roster).maximized).toBe(pane2);
    await waitFor(() => expect(screen.queryByTestId("transcript-busy-overlay")).toBeNull());

    panes._testing.reset();
    selection._testing.reset();
  });

  it("cycling onto a hidden pane checks live membership, not the click-time snapshot", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
        agent({ id: "ag-3", project_id: "p-a", name: "carol" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2", "ag-3"];
    panes.moveAgentToNewPane("p-a", roster, "ag-2"); // pane 1: alice, pane 2: bob
    panes.moveAgentToNewPane("p-a", roster, "ag-3"); // pane 3: carol
    const pane1 = panes.layoutFor("p-a", roster).panes[0]!.id;
    panes.maximizePane("p-a", roster, pane1); // pane 2 (bob) is the next hidden target
    selection.setRecipients("p-a", ["ag-3"]);
    await waitFor(() => expect(paneChipById(pane1)).toHaveAttribute("data-pane-state", "visible"));

    // ⌘⇧] targets bob's pane, but the reveal is queued behind the busy
    // spinner — bob is a member at this exact moment.
    fireEvent.keyDown(window, { key: "}", code: "BracketRight", metaKey: true, shiftKey: true });
    // A same-project gesture empties bob's pane while the cycle is still
    // pending. The click-time snapshot still says "bob"; live membership at
    // execution time is empty, so the cycle must not target or reveal it.
    const pane2 = panes.layoutFor("p-a", roster).panes[1]!.id;
    panes.unassignAgentFromPane("p-a", roster, "ag-2");

    await waitFor(() => expect(screen.queryByTestId("transcript-busy-overlay")).toBeNull());
    expect(selection.selectionFor("p-a")).toEqual(["ag-3"]);
    expect(panes.layoutFor("p-a", roster).maximized).toBe(pane1);
    expect(panes.layoutFor("p-a", roster).panes.find((p) => p.id === pane2)?.members).toEqual([]);

    panes._testing.reset();
    selection._testing.reset();
  });

  it("maximizing a pane shows the transcript spinner", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    panes.moveAgentToNewPane("p-a", roster, "ag-2"); // 2 panes
    const pane1 = panes.layoutFor("p-a", roster).panes[0]!.id;
    await waitFor(() => expect(screen.getAllByTestId("pane-maximize")).toHaveLength(2));

    await fireEvent.click(screen.getAllByTestId("pane-maximize")[0]!);
    expect(screen.getByTestId("transcript-busy-overlay")).toBeInTheDocument();
    await waitFor(() => expect(panes.layoutFor("p-a", roster).maximized).toBe(pane1));
    await waitFor(() => expect(screen.queryByTestId("transcript-busy-overlay")).toBeNull());

    panes._testing.reset();
    selection._testing.reset();
  });

  it("Restore all shows the transcript spinner", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
        agent({ id: "ag-3", project_id: "p-a", name: "carol" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2", "ag-3"];
    panes.moveAgentToNewPane("p-a", roster, "ag-2");
    panes.moveAgentToNewPane("p-a", roster, "ag-3"); // 3 panes
    // Maximize one → the other two become header tabs → "Restore all" appears.
    panes.maximizePane("p-a", roster, panes.layoutFor("p-a", roster).panes[0]!.id);
    await waitFor(() => expect(screen.getByTestId("app-pane-restore-all")).toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("app-pane-restore-all"));
    expect(screen.getByTestId("transcript-busy-overlay")).toBeInTheDocument();
    await waitFor(() => expect(panes.layoutFor("p-a", roster).maximized).toBeNull());
    await waitFor(() => expect(screen.queryByTestId("transcript-busy-overlay")).toBeNull());

    panes._testing.reset();
    selection._testing.reset();
  });

  it("Restore all appears with minimized panes and brings them all back", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
        agent({ id: "ag-3", project_id: "p-a", name: "carol" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2", "ag-3"];
    panes.moveAgentToNewPane("p-a", roster, "ag-2");
    panes.moveAgentToNewPane("p-a", roster, "ag-3"); // 3 panes
    const initial = panes.layoutFor("p-a", roster).panes;
    // Minimize two panes (no maximize) — the reported bug: Restore all was hidden.
    panes.minimizePane("p-a", roster, initial[1]!.id);
    panes.minimizePane("p-a", roster, initial[2]!.id);

    await waitFor(() => expect(screen.getByTestId("app-pane-restore-all")).toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("app-pane-restore-all"));

    // Restore all expands everything: no minimized, no maximized left.
    await waitFor(() => {
      const layout = panes.layoutFor("p-a", roster);
      expect(layout.minimized).toEqual([]);
      expect(layout.maximized).toBeNull();
    });

    panes._testing.reset();
    selection._testing.reset();
  });

  it("⌘⌥N reveals the targeted pane: restores a minimized one, replaces a maximized one", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();

    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    const p2 = panes.moveAgentToNewPane("p-a", roster, "ag-2");
    const p1 = panes.layoutFor("p-a", roster).panes[0]!.id;

    // Minimized, nothing maximized: the chord restores the pane into the row
    // — a send must never stream into an invisible pane.
    panes.minimizePane("p-a", roster, p2);
    await fireEvent.keyDown(window, { key: "2", code: "Digit2", metaKey: true, altKey: true });
    expect(selection.selectionFor("p-a")).toEqual(["ag-2"]);
    expect(panes.layoutFor("p-a", roster).minimized).toEqual([]);

    // Another pane maximized: the chord keeps focus mode but swaps which pane
    // holds it.
    panes.maximizePane("p-a", roster, p1);
    await fireEvent.keyDown(window, { key: "2", code: "Digit2", metaKey: true, altKey: true });
    expect(panes.layoutFor("p-a", roster).maximized).toBe(p2);
    expect(selection.selectionFor("p-a")).toEqual(["ag-2"]);

    panes._testing.reset();
    selection._testing.reset();
  });

  it("⌘⌥N is fully inert while targeting is locked — no retarget, no reveal", async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const selection = await import("$lib/state/recipientSelection.svelte");
    panes._testing.reset();
    selection._testing.reset();

    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [
        agent({ id: "ag-1", project_id: "p-a", name: "alice" }),
        agent({ id: "ag-2", project_id: "p-a", name: "bob" }),
      ],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const roster = ["ag-1", "ag-2"];
    const p2 = panes.moveAgentToNewPane("p-a", roster, "ag-2");
    panes.minimizePane("p-a", roster, p2);
    selection.setRecipients("p-a", ["ag-1"]);

    // Locked (prompt-render window): the gesture is atomic — neither the
    // recipient set nor pane visibility may change, or the revealed pane
    // would imply a target the refused write never made.
    const ops = await import("$lib/state/composeOperations.svelte");
    const blockingOp = ops.beginOperation("p-a", { kind: "prompt_send" })!;
    await fireEvent.keyDown(window, { key: "2", code: "Digit2", metaKey: true, altKey: true });
    expect(selection.selectionFor("p-a")).toEqual(["ag-1"]);
    expect(panes.layoutFor("p-a", roster).minimized).toEqual([p2]);

    // Unlocked: the same chord retargets and reveals.
    ops.finishOperation("p-a", blockingOp);
    await fireEvent.keyDown(window, { key: "2", code: "Digit2", metaKey: true, altKey: true });
    expect(selection.selectionFor("p-a")).toEqual(["ag-2"]);
    expect(panes.layoutFor("p-a", roster).minimized).toEqual([]);

    panes._testing.reset();
    selection._testing.reset();
  });

  it("opens the command palette with ⌘⇧P and runs a palette action", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    // Closed by default; ⌘⇧P opens it even though the welcome/sidebar own focus.
    expect(screen.queryByTestId("command-palette")).toBeNull();
    await fireEvent.keyDown(window, { key: "P", code: "KeyP", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("command-palette")).toBeInTheDocument());

    // Filter to the projects-sidebar toggle and run it; the sidebar hides.
    await fireEvent.input(screen.getByTestId("command-palette-search"), {
      target: { value: "projects sidebar" },
    });
    await fireEvent.click(screen.getByTestId("command-option-nav.toggle-projects-sidebar"));
    await waitFor(() => expect(screen.queryByTestId("command-palette")).toBeNull());
    await waitFor(() => expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument());
  });

  it("switches projects from the command palette", async () => {
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha" });
    seedProject({ projectId: "p-b", directory: DIR_B, name: "beta" });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    await fireEvent.keyDown(window, { key: "P", code: "KeyP", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("command-palette")).toBeInTheDocument());

    await fireEvent.input(screen.getByTestId("command-palette-search"), {
      target: { value: "beta" },
    });
    await fireEvent.click(screen.getByTestId("command-option-switch.p-b"));
    await waitFor(() => expect(backend.activeProjectId).toBe("p-b"));
  });

  it("opens the palette from the header button", async () => {
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha" });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("command-palette-button")).toBeInTheDocument());

    expect(screen.queryByTestId("command-palette")).toBeNull();
    await fireEvent.click(screen.getByTestId("command-palette-button"));
    await waitFor(() => expect(screen.getByTestId("command-palette")).toBeInTheDocument());
  });

  it("switches the right sidebar from the command palette", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());

    await fireEvent.keyDown(window, { key: "P", code: "KeyP", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("command-palette")).toBeInTheDocument());
    await fireEvent.input(screen.getByTestId("command-palette-search"), {
      target: { value: "pins sidebar" },
    });
    const option = screen.getByTestId("command-option-nav.toggle-right-sidebar-mode");
    expect(option).toHaveTextContent(shortcut("mod", "alt", "P"));
    await fireEvent.click(option);

    await waitFor(() => expect(screen.getByTestId("pins-sidebar")).toBeInTheDocument());
    expect(screen.queryByTestId("command-palette")).not.toBeInTheDocument();
  });

  it("suppresses other window shortcuts while the palette is open", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    await fireEvent.keyDown(window, { key: "P", code: "KeyP", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("command-palette")).toBeInTheDocument());

    // ⌘B would normally toggle the projects sidebar; while the palette owns the
    // keyboard it must be a no-op.
    await fireEvent.keyDown(window, { key: "b", metaKey: true });
    await Promise.resolve();
    expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument();
    expect(screen.getByTestId("command-palette")).toBeInTheDocument();

    // ⌘⇧P closes it again, and the suppressed shortcut works normally afterward.
    await fireEvent.keyDown(window, { key: "P", code: "KeyP", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.queryByTestId("command-palette")).toBeNull());
    await fireEvent.keyDown(window, { key: "b", metaKey: true });
    await waitFor(() => expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument());
  });

  it("⌘N opens the add-project dialog", async () => {
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha" });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    await fireEvent.keyDown(window, { key: "n", metaKey: true });
    await waitFor(() => expect(screen.getByTestId("new-project-form")).toBeInTheDocument());
  });

  it("⌘N does not open the add-project dialog while the Git view is showing", async () => {
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha" });
    backend.trackedRepos = [
      {
        repo: {
          root: DIR_A,
          name: "alpha-repo",
          default_branch: "main",
          available: true,
          is_bare: false,
          last_commit_at: null,
          local_branches: [],
          remote_branches: [],
          detached_worktrees: [],
        },
        linked_projects: {},
      } satisfies RepoListing,
    ];
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("view-toggle-git"));
    await waitFor(() => expect(screen.getByTestId("git-view")).toBeInTheDocument());

    // In the Git view ⌘N is Add-repo (handled by GitView), so App must NOT open
    // the add-project dialog.
    await fireEvent.keyDown(window, { key: "n", metaKey: true });
    await Promise.resolve();
    expect(screen.queryByTestId("new-project-form")).toBeNull();
  });

  it("⌘⇧N opens the add-agent modal when a project is active, and no-ops otherwise", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    // No active project yet → ⌘⇧N does nothing.
    await fireEvent.keyDown(window, { key: "N", code: "KeyN", metaKey: true, shiftKey: true });
    await Promise.resolve();
    expect(screen.queryByTestId("dialog-content")).toBeNull();

    // Activate the project, then ⌘⇧N opens the add-agent modal.
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());
    await fireEvent.keyDown(window, { key: "N", code: "KeyN", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("dialog-content")).toBeInTheDocument());
    expect(
      within(screen.getByTestId("dialog-content")).getByTestId("agent-name"),
    ).toBeInTheDocument();
  });

  it("opens the active project in the editor with the editor shortcut", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    const rowButton = projectRowByName("alpha").querySelector("button");
    if (rowButton === null) throw new Error("expected project row button");
    await fireEvent.click(rowButton);
    await waitFor(() => expect(backend.activeProjectId).toBe("p-a"));

    await fireEvent.keyDown(window, { key: "E", code: "KeyE", metaKey: true, shiftKey: true });

    expect(invokeMock).toHaveBeenCalledWith("open_in_editor", { path: DIR_A });
  });

  it("shows a visible error when the editor shortcut fails", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.openEditorFailure = "editor missing";
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    const rowButton = projectRowByName("alpha").querySelector("button");
    if (rowButton === null) throw new Error("expected project row button");
    await fireEvent.click(rowButton);
    await waitFor(() => expect(backend.activeProjectId).toBe("p-a"));

    await fireEvent.keyDown(window, { key: "E", code: "KeyE", metaKey: true, shiftKey: true });

    await waitFor(() =>
      expect(screen.getByTestId("banner-open-editor-failed")).toHaveTextContent("editor missing"),
    );
    await fireEvent.click(screen.getByTestId("banner-open-editor-failed-dismiss"));
    expect(screen.queryByTestId("banner-open-editor-failed")).not.toBeInTheDocument();
  });

  it("clears the editor shortcut error after a later successful shortcut", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.openEditorFailure = "editor missing";
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    const rowButton = projectRowByName("alpha").querySelector("button");
    if (rowButton === null) throw new Error("expected project row button");
    await fireEvent.click(rowButton);
    await waitFor(() => expect(backend.activeProjectId).toBe("p-a"));

    await fireEvent.keyDown(window, { key: "E", code: "KeyE", metaKey: true, shiftKey: true });
    await waitFor(() =>
      expect(screen.getByTestId("banner-open-editor-failed")).toBeInTheDocument(),
    );

    backend.openEditorFailure = null;
    await fireEvent.keyDown(window, { key: "E", code: "KeyE", metaKey: true, shiftKey: true });

    await waitFor(() =>
      expect(screen.queryByTestId("banner-open-editor-failed")).not.toBeInTheDocument(),
    );
  });

  it("ignores stale editor shortcut failures after a newer shortcut succeeds", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    const firstOpen = deferred<unknown>();
    backend.openEditorQueue = [firstOpen.promise, Promise.resolve(null)];
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    const rowButton = projectRowByName("alpha").querySelector("button");
    if (rowButton === null) throw new Error("expected project row button");
    await fireEvent.click(rowButton);
    await waitFor(() => expect(backend.activeProjectId).toBe("p-a"));

    await fireEvent.keyDown(window, { key: "E", code: "KeyE", metaKey: true, shiftKey: true });
    await fireEvent.keyDown(window, { key: "E", code: "KeyE", metaKey: true, shiftKey: true });
    firstOpen.reject(new Error("editor missing"));
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(screen.queryByTestId("banner-open-editor-failed")).not.toBeInTheDocument();
  });

  it("global shortcuts work when focus is inside the compose box", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    const textarea = screen.getByTestId("compose-textarea");
    textarea.focus();

    // ⌘B from the composer toggles the projects sidebar.
    await fireEvent.keyDown(textarea, { key: "b", metaKey: true });
    await waitFor(() => expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument());
    await fireEvent.keyDown(textarea, { key: "b", metaKey: true });
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    // ⌘⇧B from the composer toggles the agents sidebar.
    expect(screen.getByTestId("sidebar")).toBeInTheDocument();
    await fireEvent.keyDown(textarea, { key: "B", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.queryByTestId("sidebar")).not.toBeInTheDocument());
    await fireEvent.keyDown(textarea, { key: "B", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());

    // ⌘, from the composer opens settings.
    await fireEvent.keyDown(textarea, { key: ",", metaKey: true });
    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
  });

  it("global shortcuts work when focus is inside a prompt field", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.prompts = [REVIEW_PROMPT];
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-prompt-button")).toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("compose-prompt-button"));
    await waitFor(() =>
      expect(screen.getByTestId("prompt-option-local:review")).toBeInTheDocument(),
    );
    await fireEvent.click(screen.getByTestId("prompt-option-local:review"));
    const promptField = await screen.findByTestId("prompt-arg-focus");
    promptField.focus();

    // ⌘B from a prompt field toggles the projects sidebar just like the plain composer.
    await fireEvent.keyDown(promptField, { key: "b", metaKey: true });
    await waitFor(() => expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument());
    await fireEvent.keyDown(promptField, { key: "b", metaKey: true });
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    // ⌘⇧B from a prompt field toggles the agents sidebar.
    expect(screen.getByTestId("sidebar")).toBeInTheDocument();
    await fireEvent.keyDown(promptField, { key: "B", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.queryByTestId("sidebar")).not.toBeInTheDocument());
    await fireEvent.keyDown(promptField, { key: "B", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("sidebar")).toBeInTheDocument());

    // ⌘, from a prompt field opens settings.
    await fireEvent.keyDown(promptField, { key: ",", metaKey: true });
    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
  });

  it("opens prompt-source settings from the compose prompt menu", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-prompt-button")).toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("compose-prompt-button"));
    await fireEvent.click(await screen.findByTestId("prompt-menu-configure"));

    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());
    expect(screen.getByTestId("prompt-settings-section")).toHaveTextContent("Prompt servers (MCP)");
    expect(screen.getByTestId("prompt-settings-section")).toBeVisible();
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Prompts");
  });

  it("global shortcuts are suppressed inside non-composer editable elements", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    const input = document.createElement("input");
    document.body.appendChild(input);
    input.focus();

    await fireEvent.keyDown(input, { key: "b", metaKey: true });
    expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument();

    await fireEvent.keyDown(input, { key: ",", metaKey: true });
    expect(screen.queryByTestId("settings-view")).not.toBeInTheDocument();
    input.remove();
  });

  // --- Git view toggle ---

  it("toggles to the Git view (center takeover, sidebar hidden) and back", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.trackedRepos = [
      {
        repo: {
          root: DIR_A,
          name: "alpha-repo",
          default_branch: "main",
          available: true,
          is_bare: false,
          last_commit_at: null,
          local_branches: [],
          remote_branches: [],
          detached_worktrees: [],
        },
        linked_projects: {},
      } satisfies RepoListing,
    ];
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    // Toggle to Git: the view takes over the center pane and the Projects
    // sidebar hides (full-width takeover, decision D1).
    await fireEvent.click(screen.getByTestId("view-toggle-git"));
    await waitFor(() => expect(screen.getByTestId("git-view")).toBeInTheDocument());
    expect(screen.queryByTestId("projects-sidebar")).not.toBeInTheDocument();
    // The tracked repo loaded via list_tracked_repos.
    await waitFor(() => expect(screen.getByTestId("git-repo")).toBeInTheDocument());

    await fireEvent.click(screen.getByRole("button", { name: "Collapse repo" }));
    const repoList = screen.getByTestId("git-repo-list");
    repoList.scrollTop = 42;
    await fireEvent.scroll(repoList);

    // ⌘⇧G leaves and re-enters without resetting the tree position.
    await fireEvent.keyDown(window, { key: "g", code: "KeyG", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.queryByTestId("git-view")).not.toBeInTheDocument());
    expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument();

    await fireEvent.keyDown(window, { key: "g", code: "KeyG", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("git-repo")).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Expand repo" })).toBeInTheDocument();
    expect(screen.getByTestId("git-repo-list").scrollTop).toBe(42);
  });

  it("generic ⌘⇧G entry cancels a pending project reveal", async () => {
    seedProject({ projectId: "p-a", directory: DIR_A, name: "alpha" });
    backend.trackedRepos = [
      {
        repo: {
          root: DIR_A,
          name: "alpha-repo",
          default_branch: "main",
          available: true,
          is_bare: false,
          last_commit_at: null,
          local_branches: [],
          remote_branches: [],
          detached_worktrees: [],
        },
        linked_projects: {},
      } satisfies RepoListing,
    ];
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    const gitState = await import("$lib/state/gitView.svelte");
    gitState.collapsedRepoRoots.add(DIR_A);
    gitState.requestRepoReveal(DIR_A);

    await fireEvent.keyDown(window, {
      key: "g",
      code: "KeyG",
      metaKey: true,
      shiftKey: true,
    });

    await waitFor(() => expect(screen.getByTestId("git-repo")).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Expand repo" })).toBeInTheDocument();
  });

  it("shows project loading immediately when returning from Git view to an active project", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.trackedRepos = [
      {
        repo: {
          root: DIR_A,
          name: "alpha-repo",
          default_branch: "main",
          available: true,
          is_bare: false,
          last_commit_at: null,
          local_branches: [],
          remote_branches: [],
          detached_worktrees: [],
        },
        linked_projects: {},
      } satisfies RepoListing,
    ];
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("view-toggle-git"));
    await waitFor(() => expect(screen.getByTestId("git-view")).toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("view-toggle-projects"));

    expect(screen.queryByTestId("git-view")).not.toBeInTheDocument();
    expect(screen.getByTestId("project-loading")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    await expectComposeFocused();
  });

  it("opens the active project in Git view with the project shortcut", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.trackedRepos = [
      {
        repo: {
          root: DIR_A,
          name: "alpha-repo",
          default_branch: "main",
          available: true,
          is_bare: false,
          last_commit_at: null,
          local_branches: [
            {
              name: "main",
              upstream: "origin/main",
              sync: { kind: "in_sync" },
              behind_base: { kind: "unknown" },
              last_commit_at: null,
              merged: null,
              dangling: false,
              github_url: null,
              worktree: {
                path: DIR_A,
                dirty: false,
                untracked: false,
                detached_hash: null,
                warning: null,
              },
            },
          ],
          remote_branches: [
            {
              name: "origin/main",
              github_url: null,
              merged: null,
              behind_base: { kind: "unknown" },
              last_commit_at: null,
            },
          ],
          detached_worktrees: [],
        },
        linked_projects: {
          [DIR_A]: [{ id: "p-a", name: "alpha", directory: DIR_A }],
        },
      } satisfies RepoListing,
    ];
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    const rowButton = projectRowByName("alpha").querySelector("button");
    if (rowButton === null) throw new Error("expected project row button");
    await fireEvent.click(rowButton);
    await waitFor(() => expect(backend.activeProjectId).toBe("p-a"));

    await fireEvent.keyDown(window, { key: "f", code: "KeyF", metaKey: true, shiftKey: true });

    await waitFor(() => expect(screen.getByTestId("git-view")).toBeInTheDocument());
    const branch = await waitFor(() =>
      document.querySelector('[data-testid="git-branch"][data-branch="main"]'),
    );
    expect(branch).not.toBeNull();
    expect(within(branch as HTMLElement).getByTestId("branch-select")).toHaveAttribute(
      "data-selected",
      "true",
    );
  });

  it("opens the selected Git branch worktree in the editor with the editor shortcut", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    backend.trackedRepos = [
      {
        repo: {
          root: DIR_A,
          name: "alpha-repo",
          default_branch: "main",
          available: true,
          is_bare: false,
          last_commit_at: null,
          local_branches: [
            {
              name: "main",
              upstream: "origin/main",
              sync: { kind: "in_sync" },
              behind_base: { kind: "unknown" },
              last_commit_at: null,
              merged: null,
              dangling: false,
              github_url: null,
              worktree: {
                path: DIR_A,
                dirty: false,
                untracked: false,
                detached_hash: null,
                warning: null,
              },
            },
          ],
          remote_branches: [
            {
              name: "origin/main",
              github_url: null,
              merged: null,
              behind_base: { kind: "unknown" },
              last_commit_at: null,
            },
          ],
          detached_worktrees: [],
        },
        linked_projects: {
          [DIR_A]: [{ id: "p-a", name: "alpha", directory: DIR_A }],
        },
      } satisfies RepoListing,
    ];
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    const rowButton = projectRowByName("alpha").querySelector("button");
    if (rowButton === null) throw new Error("expected project row button");
    await fireEvent.click(rowButton);
    await waitFor(() => expect(backend.activeProjectId).toBe("p-a"));

    await fireEvent.keyDown(window, { key: "f", code: "KeyF", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("git-view")).toBeInTheDocument());
    await waitFor(() =>
      expect(
        document
          .querySelector('[data-testid="git-branch"][data-branch="main"]')
          ?.querySelector('[data-testid="branch-select"]'),
      ).toHaveAttribute("data-selected", "true"),
    );

    await fireEvent.keyDown(window, { key: "E", code: "KeyE", metaKey: true, shiftKey: true });

    expect(invokeMock).toHaveBeenCalledWith("open_in_editor", { path: DIR_A });
  });

  it("opens the selected detached Git worktree in the editor with the editor shortcut", async () => {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    const detachedPath = `${DIR_A}/detached`;
    backend.trackedRepos = [
      {
        repo: {
          root: DIR_A,
          name: "alpha-repo",
          default_branch: "main",
          available: true,
          is_bare: false,
          last_commit_at: null,
          local_branches: [],
          remote_branches: [],
          detached_worktrees: [
            {
              path: detachedPath,
              dirty: true,
              untracked: false,
              detached_hash: "abc1234",
              warning: null,
            },
          ],
        },
        linked_projects: {},
      } satisfies RepoListing,
    ];
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("view-toggle-git"));
    await waitFor(() => expect(screen.getByTestId("git-view")).toBeInTheDocument());
    const detachedRow = await screen.findByTestId("git-detached-worktree");
    await fireEvent.click(within(detachedRow).getByTestId("worktree-select"));
    await waitFor(() =>
      expect(within(detachedRow).getByTestId("worktree-select")).toHaveAttribute(
        "data-selected",
        "true",
      ),
    );

    await fireEvent.keyDown(window, { key: "E", code: "KeyE", metaKey: true, shiftKey: true });

    expect(invokeMock).toHaveBeenCalledWith("open_in_editor", { path: detachedPath });
  });

  // --- reading mode ---
  //
  // Reading mode's notification half is one clause in `visibleProjectId`: the
  // project reports as *not* on screen, so the Rust gate treats its completion
  // like a background project's. These tests own the frontend end of that — the
  // gate itself is tested in `desktop/src-tauri`.

  async function openProjectAlpha(): Promise<void> {
    seedProject({
      projectId: "p-a",
      directory: DIR_A,
      name: "alpha",
      agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
    });
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
    await fireEvent.click(screen.getByText("alpha"));
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
  }

  /// Index of the last `set_visible_project` write carrying `projectId`.
  function lastVisibilityWrite(projectId: string | null): number {
    let found = -1;
    invokeMock.mock.calls.forEach(([cmd, args], i) => {
      if (cmd === "set_visible_project" && (args?.projectId ?? null) === projectId) found = i;
    });
    return found;
  }

  it("reports the project as not on screen while reading mode is on", async () => {
    await openProjectAlpha();
    await waitFor(() => expect(lastVisibilityWrite("p-a")).toBeGreaterThanOrEqual(0));

    await fireEvent.click(screen.getByTestId("reading-mode-toggle"));

    // Null visibility is the whole mechanism: `should_deliver` then falls through
    // to its "a different project finished" branch.
    await waitFor(() =>
      expect(lastVisibilityWrite(null)).toBeGreaterThan(lastVisibilityWrite("p-a")),
    );
    const toggle = screen.getByTestId("reading-mode-toggle");
    expect(toggle).toHaveAttribute("aria-pressed", "true");
    expect(toggle).toHaveClass("bg-warning-soft", "hover:bg-control-hover");
    expect(toggle.querySelector("svg")).toHaveClass("text-warning");
    expect(screen.queryByTestId("compose-box")).toBeNull();
  });

  it("holds the project's visibility restore until the notification has been delivered", async () => {
    // The defect this guards: clearing reading mode restores `visible_project`,
    // and if that write reaches the gate while `notify` is still travelling, the
    // gate sees the project as on screen and suppresses the very notification
    // that ended the mode.
    //
    // Call *order* alone cannot catch this — a clear-then-notify implementation
    // still issues `notify` first, because the visibility write goes through
    // Svelte's (asynchronous) effect flush. What distinguishes correct from
    // broken is whether the restore waits for `notify` to **resolve**, so the
    // test parks the notification in flight and asserts nothing has restored
    // visibility yet.
    const notifyGate = deferred<void>();
    backend.notifyGate = notifyGate.promise;
    await openProjectAlpha();

    const textarea = screen.getByTestId("compose-textarea") as HTMLTextAreaElement;
    await fireEvent.input(textarea, { target: { value: "hi" } });
    await fireEvent.click(screen.getByTestId("compose-send"));
    await waitFor(() =>
      expect(invokeMock.mock.calls.some(([c]) => c === "send_message")).toBe(true),
    );

    await fireEvent.click(screen.getByTestId("reading-mode-toggle"));
    await waitFor(() => expect(screen.queryByTestId("compose-box")).toBeNull());
    const enabledAt = invokeMock.mock.calls.length;

    const turnId = "99999999-9999-7000-8000-999999999999";
    const channel = "agent:ag-1";
    fireTo(channel, {
      type: "turn_start",
      turn_id: turnId,
      message_id: backend.sendMessageId,
      send_id: backend.sendMessageId,
      started_at: "2026-05-20T00:00:00Z",
    });
    fireTo(channel, {
      type: "turn_end",
      turn_id: turnId,
      outcome: { status: "completed" },
      ended_at: "2026-05-20T00:00:01Z",
      usage: null,
    });
    fireTo(channel, { type: "agent_idle", agent_id: "ag-1" });

    await waitFor(() =>
      expect(invokeMock.mock.calls.slice(enabledAt).some(([c]) => c === "notify")).toBe(true),
    );

    // The notification is in flight. Reading mode must still be on, and no
    // visibility write may have restored the real project id.
    await tick();
    await tick();
    expect(screen.queryByTestId("compose-box")).toBeNull();
    expect(
      invokeMock.mock.calls
        .slice(enabledAt)
        .some(([c, a]) => c === "set_visible_project" && a?.projectId === "p-a"),
    ).toBe(false);

    notifyGate.resolve();

    // Delivered — reading mode turns itself off, and the compose box coming back
    // is the user-visible half of the same event.
    await waitFor(() => expect(screen.getByTestId("compose-box")).toBeInTheDocument());
    const after = invokeMock.mock.calls.slice(enabledAt);
    const notifyIdx = after.findIndex(([c]) => c === "notify");
    const restoreIdx = after.findIndex(
      ([c, a]) => c === "set_visible_project" && a?.projectId === "p-a",
    );
    expect(notifyIdx).toBeGreaterThanOrEqual(0);
    expect(restoreIdx).toBeGreaterThan(notifyIdx);
  });

  it("clears reading mode on the silent path, where a cancelled project never notifies", async () => {
    await openProjectAlpha();
    // The composer's own mount focus lands a frame late; let it settle so it
    // can't be mistaken for the focus under test.
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toHaveFocus());

    const textarea = screen.getByTestId("compose-textarea") as HTMLTextAreaElement;
    await fireEvent.input(textarea, { target: { value: "hi" } });
    await fireEvent.click(screen.getByTestId("compose-send"));
    await waitFor(() =>
      expect(invokeMock.mock.calls.some(([c]) => c === "send_message")).toBe(true),
    );

    await fireEvent.click(screen.getByTestId("reading-mode-toggle"));
    await waitFor(() => expect(screen.queryByTestId("compose-box")).toBeNull());
    const enabledAt = invokeMock.mock.calls.length;

    const turnId = "99999999-9999-7000-8000-99999999999a";
    const channel = "agent:ag-1";
    fireTo(channel, {
      type: "turn_start",
      turn_id: turnId,
      message_id: backend.sendMessageId,
      send_id: backend.sendMessageId,
      started_at: "2026-05-20T00:00:00Z",
    });
    fireTo(channel, {
      type: "turn_end",
      turn_id: turnId,
      outcome: { status: "cancelled", source: "user" },
      ended_at: "2026-05-20T00:00:01Z",
      usage: null,
    });
    fireTo(channel, { type: "agent_idle", agent_id: "ag-1" });

    await waitFor(() => expect(screen.getByTestId("compose-box")).toBeInTheDocument());
    // The flush ran and cleared, but stayed silent — a cancel is something the
    // user did while present.
    expect(invokeMock.mock.calls.slice(enabledAt).some(([c]) => c === "notify")).toBe(false);
    // The agents are done, so the user is back to type.
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toHaveFocus());
  });

  it("stays on for a project that is already quiet", async () => {
    // Deliberate: reading a finished transcript without the compose box in the
    // way is a legitimate use, so nothing self-clears until later work settles.
    // A level-checked auto-off would clear this on the very next tick.
    await openProjectAlpha();
    await fireEvent.click(screen.getByTestId("reading-mode-toggle"));
    await waitFor(() => expect(screen.queryByTestId("compose-box")).toBeNull());

    await tick();
    await tick();

    expect(screen.queryByTestId("compose-box")).toBeNull();
    expect(screen.getByTestId("reading-mode-toggle")).toHaveAttribute("aria-pressed", "true");
  });

  it("toggles reading mode with the keyboard, including back out of it", async () => {
    // The way out matters more than the way in: with the compose box hidden the
    // chord has to keep working, so it must not be gated on the composer.
    await openProjectAlpha();
    // The composer's own mount focus lands a frame late; let it settle so it
    // can't be mistaken for the focus under test.
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toHaveFocus());

    await fireEvent.keyDown(window, { key: "R", code: "KeyR", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.queryByTestId("compose-box")).toBeNull());
    expect(screen.getByTestId("reading-mode-toggle")).toHaveAttribute("aria-pressed", "true");

    await fireEvent.keyDown(window, { key: "R", code: "KeyR", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("compose-box")).toBeInTheDocument());
    expect(screen.getByTestId("reading-mode-toggle")).toHaveAttribute("aria-pressed", "false");
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toHaveFocus());
  });

  it("focuses the compose box when the toggle turns reading mode off", async () => {
    await openProjectAlpha();
    // The composer's own mount focus lands a frame late; let it settle so it
    // can't be mistaken for the focus under test.
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toHaveFocus());
    const toggle = screen.getByTestId("reading-mode-toggle");
    await fireEvent.click(toggle);
    await waitFor(() => expect(screen.queryByTestId("compose-box")).toBeNull());

    // A real click leaves focus on the button; the returning box must take it.
    toggle.focus();
    await fireEvent.click(toggle);
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toHaveFocus());
  });

  it("focuses the compose box when the palette turns reading mode off", async () => {
    // The palette's dialog hands focus back to whatever held it before it
    // opened, so the compose focus has to land after that restore.
    await openProjectAlpha();
    // The composer's own mount focus lands a frame late; let it settle so it
    // can't be mistaken for the focus under test.
    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toHaveFocus());
    const toggle = screen.getByTestId("reading-mode-toggle");
    await fireEvent.click(toggle);
    await waitFor(() => expect(screen.queryByTestId("compose-box")).toBeNull());

    toggle.focus();
    await fireEvent.keyDown(window, { key: "P", code: "KeyP", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("command-palette")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("command-option-project.reading-mode"));
    await waitFor(() => expect(screen.queryByTestId("command-palette")).toBeNull());

    await waitFor(() => expect(screen.getByTestId("compose-textarea")).toHaveFocus());
  });

  it("keeps the warning of a removal that deleted the agent but failed to save", async () => {
    // The sidebar shows a removal error inside the agent's card, and the
    // re-read that follows a failed removal drops the card when the agent is
    // gone. The warning must outlive the card.
    //
    // jsdom has no Web Animations API, and the agent's actions menu asks for
    // its running animations as the card it belongs to unmounts. Supplied for
    // this test only: across the suite it changes how menus close in tests
    // that depend on today's jsdom behavior.
    const prototype = Element.prototype as { getAnimations?: () => Animation[] };
    const hadGetAnimations = prototype.getAnimations !== undefined;
    if (!hadGetAnimations) prototype.getAnimations = () => [];
    try {
      seedProject({
        projectId: "p-a",
        directory: DIR_A,
        name: "alpha",
        agents: [
          agent({ id: "ag-1", project_id: "p-a", name: "assistant" }),
          agent({ id: "ag-2", project_id: "p-a", name: "reviewer" }),
        ],
      });
      await mountApp();
      await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
      await fireEvent.click(screen.getByText("alpha"));
      await waitFor(() => expect(screen.getAllByTestId("sidebar-agent")).toHaveLength(2));
      backend.failRemoveAfterDeleting =
        "the agent was removed, but saving the change failed, so it may reappear after a crash";

      const triggers = await screen.findAllByTestId("agent-actions-trigger");
      await fireEvent.click(triggers[1]!);
      await fireEvent.click(await screen.findByTestId("agent-action-remove"));
      await fireEvent.click(screen.getByTestId("agent-remove-confirm"));

      const banner = await screen.findByTestId("banner-agent-remove-warning-ag-2");
      expect(banner).toHaveTextContent(
        "reviewer: the agent was removed, but saving the change failed",
      );
      await waitFor(() => expect(screen.getAllByTestId("sidebar-agent")).toHaveLength(1));
      expect(screen.queryByTestId("agent-remove-error")).not.toBeInTheDocument();

      await fireEvent.click(screen.getByTestId("banner-agent-remove-warning-ag-2-dismiss"));
      expect(screen.queryByTestId("banner-agent-remove-warning-ag-2")).not.toBeInTheDocument();
    } finally {
      if (!hadGetAnimations) delete prototype.getAnimations;
    }
  });

  it("keeps the way out of reading mode when the project's last agent is removed", async () => {
    // The mode outlives the roster, so anything gating its exit must be
    // transient-by-navigation. A roster condition is not: with reading mode on
    // for a quiet project, removing the last agent left the toggle unrendered,
    // the chord inert and the palette entry disabled, with nothing to clear the
    // mode — a quiet project produces no idle transition for the fallback and no
    // tracked outcome for the flush.
    await openProjectAlpha();
    await fireEvent.click(screen.getByTestId("reading-mode-toggle"));
    await waitFor(() => expect(screen.queryByTestId("compose-box")).toBeNull());

    const ws = await import("$lib/state/workspace.svelte");
    await ws.removeAgent("ag-1");
    // Zero agents: the center pane becomes the create-agent form.
    await waitFor(() => expect(screen.getByTestId("mode-toggle")).toBeInTheDocument());

    // Still on, and still escapable by both routes.
    expect(screen.getByTestId("reading-mode-toggle")).toHaveAttribute("aria-pressed", "true");
    await fireEvent.keyDown(window, { key: "R", code: "KeyR", metaKey: true, shiftKey: true });
    await waitFor(() =>
      expect(screen.getByTestId("reading-mode-toggle")).toHaveAttribute("aria-pressed", "false"),
    );
  });

  it("explains the preference reading mode depends on, instead of overriding it", async () => {
    // `notify_while_focused` defaults off, so a user on defaults who turns
    // reading mode on gets nothing. Silently ignoring their setting would be
    // worse than saying which one is in the way.
    await openProjectAlpha();
    expect(screen.queryByTestId("reading-mode-hint")).toBeNull();

    await fireEvent.click(screen.getByTestId("reading-mode-toggle"));
    await waitFor(() =>
      expect(screen.getByTestId("reading-mode-hint")).toHaveTextContent(
        /Also notify me about other projects/,
      ),
    );

    // With notifications off altogether, the hint names the quick ways back on
    // rather than sending the user to Settings.
    const prefs = await import("$lib/preferences.svelte");
    await waitFor(() => expect(prefs.preferenceLoadState.ready).toBe(true));
    await fireEvent.keyDown(window, { key: "M", code: "KeyM", metaKey: true, shiftKey: true });
    await waitFor(() =>
      expect(screen.getByTestId("reading-mode-hint")).toHaveTextContent(/crossed-out bell/),
    );
  });

  it("opens Notifications from the reading-mode hint after visiting another settings page", async (): Promise<void> => {
    await openProjectAlpha();
    await fireEvent.click(screen.getByTestId("settings-button"));
    await fireEvent.click(screen.getByRole("button", { name: "Prompts" }));
    await fireEvent.click(screen.getByTestId("settings-close"));
    await fireEvent.click(screen.getByTestId("reading-mode-toggle"));
    const hint = await screen.findByTestId("reading-mode-hint");
    await fireEvent.click(within(hint).getByRole("button", { name: "Open settings" }));
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Notifications");
    expect(screen.getByTestId("notify-while-focused-toggle")).toBeVisible();
  });

  // --- notifications toggle ---

  /// The `notify_on_completion` value of the latest preference save, or
  /// undefined when none has been issued.
  function lastSavedNotifyPreference(): boolean | undefined {
    const call = invokeMock.mock.calls.filter(([c]) => c === "set_preferences").at(-1);
    const saved = call?.[1]?.preferences as { notify_on_completion?: boolean } | undefined;
    return saved?.notify_on_completion;
  }

  it("⌘⇧M turns notifications off and on, with a crossed-out bell in the header while they are off", async () => {
    const prefs = await import("$lib/preferences.svelte");
    await openProjectAlpha();
    await waitFor(() => expect(prefs.preferenceLoadState.ready).toBe(true));
    expect(screen.queryByTestId("notifications-off-button")).toBeNull();

    await fireEvent.keyDown(window, { key: "M", code: "KeyM", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("notifications-off-button")).toBeInTheDocument());
    expect(prefs.preferences.notify_on_completion).toBe(false);
    await waitFor(() => expect(lastSavedNotifyPreference()).toBe(false));

    // The bell is the way back on.
    await fireEvent.click(screen.getByTestId("notifications-off-button"));
    await waitFor(() => expect(screen.queryByTestId("notifications-off-button")).toBeNull());
    expect(prefs.preferences.notify_on_completion).toBe(true);
    await waitFor(() => expect(lastSavedNotifyPreference()).toBe(true));
  });

  it("⌘⇧M works from a text field, where other chords are held back", async () => {
    // A Settings field is where a user is most likely to reach for it, and the
    // chord types nothing a field could need.
    const prefs = await import("$lib/preferences.svelte");
    await openProjectAlpha();
    await waitFor(() => expect(prefs.preferenceLoadState.ready).toBe(true));
    await fireEvent.keyDown(window, { key: ",", metaKey: true });
    await waitFor(() => expect(screen.getByTestId("settings-view")).toBeInTheDocument());

    const field = screen.getByTestId("external-editor-command");
    field.focus();
    await fireEvent.keyDown(field, { key: "M", code: "KeyM", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("notifications-off-button")).toBeInTheDocument());
    expect(prefs.preferences.notify_on_completion).toBe(false);
  });

  it("the palette lists the notifications toggle, titled by the current state", async () => {
    await openProjectAlpha();
    await fireEvent.keyDown(window, { key: "P", code: "KeyP", metaKey: true, shiftKey: true });
    await waitFor(() => expect(screen.getByTestId("command-palette")).toBeInTheDocument());
    const option = screen.getByTestId("command-option-nav.toggle-notifications");
    expect(option).toHaveTextContent("Turn off notifications");
    await fireEvent.click(option);
    await waitFor(() => expect(screen.queryByTestId("command-palette")).toBeNull());
    await waitFor(() => expect(screen.getByTestId("notifications-off-button")).toBeInTheDocument());

    await fireEvent.keyDown(window, { key: "P", code: "KeyP", metaKey: true, shiftKey: true });
    await waitFor(() =>
      expect(screen.getByTestId("command-option-nav.toggle-notifications")).toHaveTextContent(
        "Turn on notifications",
      ),
    );
  });

  it("the chord waits for preferences to load, so it never flips a value it has not seen", async () => {
    // Before the saved preferences arrive the store holds the default (on). A
    // flip computed from that could land as "off" for a user whose saved value
    // was already off, the opposite of what they pressed for.
    const prefs = await import("$lib/preferences.svelte");
    const gate = deferred<void>();
    backend.preferencesGate = gate.promise;
    await mountApp();
    await waitFor(() => expect(screen.getByTestId("welcome-add-project")).toBeInTheDocument());

    await fireEvent.keyDown(window, { key: "M", code: "KeyM", metaKey: true, shiftKey: true });
    expect(prefs.preferences.notify_on_completion).toBe(true);
    expect(lastSavedNotifyPreference()).toBeUndefined();

    gate.resolve();
    await waitFor(() => expect(prefs.preferenceLoadState.ready).toBe(true));
    await fireEvent.keyDown(window, { key: "M", code: "KeyM", metaKey: true, shiftKey: true });
    await waitFor(() => expect(prefs.preferences.notify_on_completion).toBe(false));
  });

  describe("unavailable project directory", () => {
    const ASSISTANT = agent({ id: "ag-1", project_id: "p-a", name: "assistant" });

    async function openAlpha(): Promise<void> {
      await mountApp();
      await fireEvent.click(await screen.findByText("alpha"));
      await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
    }

    it("gates sending behind a banner that names the missing folder", async () => {
      seedProject({ projectId: "p-a", name: "alpha", available: false, agents: [ASSISTANT] });
      await openAlpha();

      const banner = await screen.findByTestId("banner-project-directory-unavailable");
      expect(banner).toHaveTextContent(`no longer exists at ${DIR_A}`);
      expect(banner).toHaveTextContent("Put it back at that location");
      expect(screen.getByTestId("banner-project-directory-unavailable-action")).toHaveTextContent(
        "Locate folder…",
      );

      await fireEvent.input(screen.getByTestId("compose-textarea"), { target: { value: "hi" } });
      expect((screen.getByTestId("compose-send") as HTMLButtonElement).disabled).toBe(true);
      await fireEvent.keyDown(screen.getByTestId("compose-textarea"), {
        key: "Enter",
        metaKey: true,
      });
      expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "send_message")).toHaveLength(0);
    });

    it("locates the folder from the banner, lifting the gate and keeping the draft", async () => {
      seedProject({ projectId: "p-a", name: "alpha", available: false, agents: [ASSISTANT] });
      await openAlpha();
      await screen.findByTestId("banner-project-directory-unavailable");
      await fireEvent.input(screen.getByTestId("compose-textarea"), { target: { value: "hi" } });

      openDialogMock.mockResolvedValueOnce(DIR_B);
      await fireEvent.click(screen.getByTestId("banner-project-directory-unavailable-action"));

      await waitFor(() =>
        expect(invokeMock).toHaveBeenCalledWith("set_project_directory", {
          projectId: "p-a",
          newPath: DIR_B,
        }),
      );
      await waitFor(() =>
        expect(
          screen.queryByTestId("banner-project-directory-unavailable"),
        ).not.toBeInTheDocument(),
      );
      expect((screen.getByTestId("compose-textarea") as HTMLTextAreaElement).value).toBe("hi");
      expect((screen.getByTestId("compose-send") as HTMLButtonElement).disabled).toBe(false);
      expect(screen.queryByTestId("project-unavailable")).not.toBeInTheDocument();
    });

    it("clears Working when the host stops the agent to change the folder", async () => {
      const { layout } = await import("$lib/layout.svelte");
      const { refreshProjectRegistry } = await import("$lib/state/workspace.svelte");
      layout.rightSidebarOpen = true;
      seedProject({ projectId: "p-a", name: "alpha", agents: [ASSISTANT] });
      await openAlpha();
      const card = await screen.findByTestId("sidebar-agent");
      const channel = `agent:${ASSISTANT.id}`;
      const turnId = "88888888-8888-7000-8000-888888888888";
      fireTo(channel, {
        type: "turn_start",
        turn_id: turnId,
        message_id: backend.sendMessageId,
        send_id: backend.sendMessageId,
        started_at: "2026-05-20T00:00:00Z",
      });
      await waitFor(() =>
        expect(within(card).getByTestId("agent-status")).toHaveTextContent("Working"),
      );
      backend.projects[0]!.directory_available = false;
      await refreshProjectRegistry();

      const dispatch = invokeMock.getMockImplementation()!;
      invokeMock.mockImplementation(async (cmd, args) => {
        const result = await dispatch(cmd, args);
        if (cmd === "set_project_directory") {
          type TurnEnd = Extract<NormalizedEvent, { type: "turn_end" }>;
          type FolderChangeEvent = Pick<TurnEnd, "type" | "outcome"> | { type: "agent_idle" };
          for (const event of folderChangeAgentEvents as FolderChangeEvent[]) {
            fireTo(
              channel,
              event.type === "agent_idle"
                ? { ...event, agent_id: ASSISTANT.id }
                : { ...event, turn_id: turnId, ended_at: "2026-05-20T00:00:01Z", usage: null },
            );
          }
        }
        return result;
      });
      try {
        openDialogMock.mockResolvedValueOnce(DIR_B);
        await fireEvent.click(
          await screen.findByTestId("banner-project-directory-unavailable-action"),
        );
        await waitFor(() =>
          expect(screen.queryByTestId("banner-project-directory-unavailable")).toBeNull(),
        );
        expect(card).toBeInTheDocument();
        expect(within(card).queryByText("Working")).not.toBeInTheDocument();
      } finally {
        invokeMock.mockImplementation(dispatch);
      }
    });

    it("locates the folder from the sidebar row menu through the same flow", async () => {
      seedProject({ projectId: "p-a", name: "alpha", available: false, agents: [ASSISTANT] });
      await mountApp();
      await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());

      openDialogMock.mockResolvedValueOnce(DIR_B);
      await fireEvent.click(screen.getByTestId("project-actions-trigger"));
      await fireEvent.click(await screen.findByTestId("project-action-locate"));

      await waitFor(() =>
        expect(invokeMock).toHaveBeenCalledWith("set_project_directory", {
          projectId: "p-a",
          newPath: DIR_B,
        }),
      );
      await waitFor(() => expect(screen.queryByTestId("project-unavailable")).toBeNull());
    });

    it("leaves everything alone when the folder picker is cancelled", async () => {
      seedProject({ projectId: "p-a", name: "alpha", available: false, agents: [ASSISTANT] });
      await openAlpha();
      await screen.findByTestId("banner-project-directory-unavailable");

      openDialogMock.mockResolvedValueOnce(null);
      await fireEvent.click(screen.getByTestId("banner-project-directory-unavailable-action"));
      await waitFor(() => expect(openDialogMock).toHaveBeenCalled());

      expect(invokeMock.mock.calls.some(([cmd]) => cmd === "set_project_directory")).toBe(false);
      expect(screen.getByTestId("banner-project-directory-unavailable")).toBeInTheDocument();
    });

    it("reports a refused move verbatim and keeps the repair offered", async () => {
      seedProject({ projectId: "p-a", name: "alpha", available: false, agents: [ASSISTANT] });
      backend.failRelocateFor.set("p-a", {
        message: "a project named alpha already lives there",
        applied: false,
      });
      await openAlpha();
      await screen.findByTestId("banner-project-directory-unavailable");

      openDialogMock.mockResolvedValueOnce(DIR_B);
      await fireEvent.click(screen.getByTestId("banner-project-directory-unavailable-action"));

      const failure = await screen.findByTestId("banner-project-relocate-failed-p-a");
      expect(failure).toHaveTextContent("a project named alpha already lives there");
      expect(screen.getByTestId("banner-project-directory-unavailable")).toBeInTheDocument();

      await fireEvent.click(screen.getByTestId("banner-project-relocate-failed-p-a-dismiss"));
      expect(screen.queryByTestId("banner-project-relocate-failed-p-a")).not.toBeInTheDocument();
    });

    it("shows the moved folder even when the backend could not confirm the write", async () => {
      // The uncertain commit: the index write landed but its durability was not
      // confirmed, so the command errors after the row moved. The list must be
      // re-read anyway, or the app keeps gating a folder the backend already uses.
      seedProject({ projectId: "p-a", name: "alpha", available: false, agents: [ASSISTANT] });
      backend.failRelocateFor.set("p-a", {
        message: "index written but not yet synced",
        applied: true,
      });
      await openAlpha();
      await screen.findByTestId("banner-project-directory-unavailable");

      openDialogMock.mockResolvedValueOnce(DIR_B);
      await fireEvent.click(screen.getByTestId("banner-project-directory-unavailable-action"));

      await screen.findByTestId("banner-project-relocate-failed-p-a");
      await waitFor(() =>
        expect(
          screen.queryByTestId("banner-project-directory-unavailable"),
        ).not.toBeInTheDocument(),
      );
      await fireEvent.input(screen.getByTestId("compose-textarea"), { target: { value: "hi" } });
      expect((screen.getByTestId("compose-send") as HTMLButtonElement).disabled).toBe(false);
    });

    it("re-opens a project that could not open until its folder was located", async () => {
      seedProject({ projectId: "p-a", name: "alpha", available: false, agents: [ASSISTANT] });
      backend.failOpenFor.set("p-a", { type: "other", message: "working directory unreadable" });
      await mountApp();
      await fireEvent.click(await screen.findByText("alpha"));
      await waitFor(() => expect(screen.getByTestId("activation-error")).toBeInTheDocument());

      openDialogMock.mockResolvedValueOnce(DIR_B);
      await fireEvent.click(screen.getByTestId("banner-project-directory-unavailable-action"));

      await waitFor(() => expect(screen.getByTestId("compose-textarea")).toBeInTheDocument());
      expect(screen.queryByTestId("activation-error")).not.toBeInTheDocument();
    });

    it("still opens the sidebar at launch when a focus refresh overlaps the startup read", async () => {
      // The startup read decides, once per session, whether to force the
      // sidebar open. A focus event on launch starts a second read; the two
      // must not cancel each other into an empty list.
      seedProject({ projectId: "p-a", name: "alpha", agents: [ASSISTANT] });
      const { layout } = await import("$lib/layout.svelte");
      layout.projectsSidebarOpen = false;
      let release: () => void = () => {};
      backend.listProjectsGate = new Promise<void>((r) => (release = r));

      await mountApp();
      window.dispatchEvent(new Event("focus"));
      await tick();
      release();

      await waitFor(() => expect(screen.getByTestId("projects-sidebar")).toBeInTheDocument());
      expect(layout.projectsSidebarOpen).toBe(true);
    });

    it("clears the banner and the gate once a refresh sees the folder again", async () => {
      seedProject({ projectId: "p-a", name: "alpha", available: false, agents: [ASSISTANT] });
      await openAlpha();
      await screen.findByTestId("banner-project-directory-unavailable");
      await fireEvent.input(screen.getByTestId("compose-textarea"), { target: { value: "hi" } });

      const row = backend.projects.find((project) => project.id === "p-a");
      if (row === undefined) throw new Error("expected seeded project");
      row.directory_available = true;
      window.dispatchEvent(new Event("focus"));

      await waitFor(() =>
        expect(
          screen.queryByTestId("banner-project-directory-unavailable"),
        ).not.toBeInTheDocument(),
      );
      expect((screen.getByTestId("compose-textarea") as HTMLTextAreaElement).value).toBe("hi");
      expect((screen.getByTestId("compose-send") as HTMLButtonElement).disabled).toBe(false);
    });

    it("notices a folder that vanished while the app was in the background, on window focus", async () => {
      seedProject({ projectId: "p-a", name: "alpha", agents: [ASSISTANT] });
      await openAlpha();
      expect(screen.queryByTestId("banner-project-directory-unavailable")).not.toBeInTheDocument();

      const row = backend.projects.find((project) => project.id === "p-a");
      if (row === undefined) throw new Error("expected seeded project");
      row.directory_available = false;
      window.dispatchEvent(new Event("focus"));

      await screen.findByTestId("banner-project-directory-unavailable");
      expect(screen.getByTestId("project-unavailable")).toBeInTheDocument();
    });

    it("re-checks on visibility change too, and only when becoming visible", async () => {
      seedProject({ projectId: "p-a", name: "alpha", agents: [ASSISTANT] });
      await openAlpha();
      const listsBefore = invokeMock.mock.calls.filter(([cmd]) => cmd === "list_projects").length;
      const row = backend.projects.find((project) => project.id === "p-a");
      if (row === undefined) throw new Error("expected seeded project");
      row.directory_available = false;

      const original = Object.getOwnPropertyDescriptor(document, "visibilityState");
      try {
        Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true });
        document.dispatchEvent(new Event("visibilitychange"));
        await tick();
        expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "list_projects").length).toBe(
          listsBefore,
        );

        Object.defineProperty(document, "visibilityState", {
          value: "visible",
          configurable: true,
        });
        document.dispatchEvent(new Event("visibilitychange"));
        await screen.findByTestId("banner-project-directory-unavailable");
      } finally {
        if (original === undefined) {
          delete (document as { visibilityState?: unknown }).visibilityState;
        } else {
          Object.defineProperty(document, "visibilityState", original);
        }
      }
    });

    it("re-checks when a send fails before its turn starts, without waiting for focus", async () => {
      seedProject({ projectId: "p-a", name: "alpha", agents: [ASSISTANT] });
      await openAlpha();
      await fireEvent.input(screen.getByTestId("compose-textarea"), { target: { value: "hi" } });
      await fireEvent.click(screen.getByTestId("compose-send"));
      await waitFor(() =>
        expect(invokeMock.mock.calls.some(([cmd]) => cmd === "send_message")).toBe(true),
      );

      // The folder went away under the app; the backend's answer is the
      // truthful spawn failure, which is the signal the list is stale.
      const row = backend.projects.find((project) => project.id === "p-a");
      if (row === undefined) throw new Error("expected seeded project");
      row.directory_available = false;
      fireTo(`agent:${ASSISTANT.id}`, {
        type: "message_failed",
        message_id: backend.sendMessageId,
        send_id: null,
        agent_id: ASSISTANT.id,
        error: `working directory no longer exists: ${DIR_A}`,
        at: "2026-05-20T00:00:06Z",
      });

      await screen.findByTestId("banner-project-directory-unavailable");
    });
  });

  describe("changes another client makes", () => {
    it("shows an agent another client created in the open project's sidebar without a reload", async () => {
      seedProject({
        projectId: "p-a",
        agents: [agent({ id: "ag-1", project_id: "p-a", name: "assistant" })],
      });
      await mountApp();
      await waitFor(() => expect(screen.getByTestId("project-row")).toBeInTheDocument());
      await fireEvent.click(screen.getByText("alpha"));
      await waitFor(() => expect(screen.getAllByTestId("sidebar-agent")).toHaveLength(1));

      backend.rosters.set("p-a", [
        ...(backend.rosters.get("p-a") ?? []),
        agent({ id: "ag-2", project_id: "p-a", name: "helper" }),
      ]);
      fireTo("desktop_roster_changed", { project_id: "p-a" } as unknown as NormalizedEvent);

      await waitFor(() => expect(screen.getAllByTestId("sidebar-agent")).toHaveLength(2));
      expect(
        within(screen.getAllByTestId("sidebar-agent")[1]!).getByText("helper"),
      ).toBeInTheDocument();
    });
  });

  describe("Archived projects", () => {
    it.each([false, true])(
      "requires a separate restore even for an empty roster (%s)",
      async (empty): Promise<void> => {
        seedProject({
          projectId: "p-a",
          agents: empty ? [] : [agent({ project_id: "p-a", id: "a-a" })],
        });
        backend.projects[0]!.archived = true;
        mountApp();
        await fireEvent.click(await screen.findByTestId("project-view-archived"));
        await fireEvent.click(within(projectRowByName("alpha")).getByTestId("project-select"));
        expect(await screen.findByTestId("archived-project-panel")).toBeInTheDocument();
        expect(screen.queryByTestId("compose-textarea")).toBeNull();
        expect(screen.queryByTestId("confirm-create-agent")).toBeNull();

        backend.restoreError = "Could not restore this project.";
        await fireEvent.click(screen.getByRole("button", { name: /^Unarchive$/ }));
        expect(
          await screen.findByText("Could not restore this project.", { exact: true }),
        ).toBeInTheDocument();
        expect(screen.getByTestId("archived-project-panel")).toBeInTheDocument();

        backend.restoreError = null;
        await fireEvent.click(screen.getByRole("button", { name: /^Unarchive$/ }));
        const input = empty ? "confirm-create-agent" : "compose-textarea";
        expect(await screen.findByTestId(input)).toBeInTheDocument();
        expect(backend.activeProjectId).toBe("p-a");
        expect(
          invokeMock.mock.calls.filter(([cmd]) =>
            ["send_message", "create_agent", "fork_and_send", "invoke_workflow"].includes(cmd),
          ),
        ).toEqual([]);
      },
    );
    it("closes Add agent and blocks its shortcut when MCP archives the selected project", async (): Promise<void> => {
      seedProject({ projectId: "p-a", agents: [agent({ project_id: "p-a", id: "a-a" })] });
      mountApp();
      await fireEvent.click(await screen.findByTestId("project-select"));
      await fireEvent.click(await screen.findByTestId("sidebar-add-agent"));
      expect(await screen.findByTestId("confirm-create-agent")).toBeInTheDocument();

      backend.projects[0] = { ...backend.projects[0]!, archived: true, archive_revision: 1 };
      fireTo("projects_changed", undefined as unknown as NormalizedEvent);
      expect(await screen.findByTestId("archived-project-panel")).toBeInTheDocument();
      expect(screen.queryByTestId("confirm-create-agent")).toBeNull();
      await fireEvent.click(screen.getByTestId("command-palette-button"));
      const add = await screen.findByTestId("command-option-project.add-agent");
      expect(add).toHaveAttribute("aria-disabled", "true");
      await fireEvent.click(add);
      expect(screen.getByTestId("command-palette")).toBeInTheDocument();
      await fireEvent.keyDown(screen.getByTestId("command-palette-search"), { key: "Escape" });
      await fireEvent.keyDown(window, { key: "N", metaKey: true, shiftKey: true });
      expect(screen.queryByTestId("confirm-create-agent")).toBeNull();
      expect(
        invokeMock.mock.calls.some(([cmd]) => cmd === "create_agent" || cmd === "attach_agent"),
      ).toBe(false);
    });
  });
});
