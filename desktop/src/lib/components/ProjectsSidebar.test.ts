import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import type { AgentRecord, ProjectListing } from "$lib/types";
// Static import so the component-tree transform happens at module collection,
// not inside the first test's timeout (cold CI transforms have no vite cache).
// `vi.mock` is hoisted above imports, so the mocks below still apply.
import ProjectsSidebar from "./ProjectsSidebar.svelte";
import { workflowRuns, _testing as workflowsTesting } from "$lib/state/workflows.svelte";
import type { WorkflowRunInfo } from "$lib/types";
import { PROJECT_DELETE_TOOLTIP } from "$lib/projectDeletion";

const invokeMock = vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(
  async () => undefined,
);
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => invokeMock(cmd, args),
}));
const eventListeners = new Map<string, (event: { payload: unknown }) => void>();
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, listener: (event: { payload: unknown }) => void) => {
    eventListeners.set(name, listener);
    return () => eventListeners.delete(name);
  }),
}));
type RevealProjectBranchResult =
  | { kind: "revealed" }
  | { kind: "unresolved" }
  | { kind: "superseded" }
  | { kind: "failed"; message: string };

const revealProjectBranchMock = vi.fn<
  (projectId: string, directory: string) => Promise<RevealProjectBranchResult>
>(async () => ({ kind: "revealed" }));
vi.mock("$lib/state/gitView.svelte", () => ({
  revealProjectBranch: (projectId: string, directory: string) =>
    revealProjectBranchMock(projectId, directory),
}));

async function loadState() {
  return await import("$lib/state/index.svelte");
}
async function loadWorkspace() {
  return await import("$lib/state/workspace.svelte");
}

const observerStops: (() => void)[] = [];

async function startActivityObserver(
  getNow: () => string = () => "2026-05-25T12:00:00.000Z",
): Promise<void> {
  const ws = await loadWorkspace();
  observerStops.push(ws.startProjectActivityObserver(getNow));
}

const PROJECT_1 = "00000000-0000-7000-8000-0000000000f1";
const PROJECT_2 = "00000000-0000-7000-8000-0000000000f2";
const AGENT_1 = "00000000-0000-7000-8000-00000000000a";

function project(id: string): ProjectListing {
  return {
    id,
    name: `proj-${id.slice(-2)}`,
    created_at: "2026-05-16T00:00:00Z",
    directory: `/work/${id.slice(-2)}`,
    directory_available: true,
    last_activity: "2026-05-16T00:00:00Z",
    archived: false,
  };
}

function agent(id: string, projectId: string): AgentRecord {
  return {
    id,
    project_id: projectId,
    name: `agent-${id.slice(-1)}`,
    harness: "claude_code",
    session_locator: null,
    model: null,
    effort: null,
    model_choices: [],
    effort_choices: [],
    compaction_limit: "1m",
    created_at: "2026-05-16T00:00:00Z",
  };
}

async function openProjectActions(index = 0): Promise<HTMLElement> {
  const triggers = await screen.findAllByTestId("project-actions-trigger");
  const trigger = triggers.at(index);
  if (trigger === undefined) throw new Error("expected project actions trigger");
  await fireEvent.click(trigger);
  const menus = await screen.findAllByTestId("project-actions-menu");
  const menu = menus.at(-1);
  if (menu === undefined) throw new Error("expected project actions menu");
  return menu;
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

const onLocateFolderMock = vi.fn<(project: ProjectListing) => void>();
const noopProps = {
  onAddProject: () => {},
  onOpenSettings: () => {},
  onOpenUpdateSettings: () => {},
  onProjectSelect: () => {},
  onToggleSidebar: () => {},
  onLocateFolder: (project: ProjectListing) => onLocateFolderMock(project),
};

beforeEach(() => {
  onLocateFolderMock.mockReset();
  invokeMock.mockReset();
  invokeMock.mockResolvedValue(undefined);
  revealProjectBranchMock.mockReset();
  revealProjectBranchMock.mockResolvedValue({ kind: "revealed" });
});

afterEach(async () => {
  for (const stop of observerStops.splice(0)) stop();
  const state = await loadState();
  state._testing.reset();
  const ws = await loadWorkspace();
  ws._testing.reset();
  workflowsTesting.reset();
});

/// Seed a project with one agent that has a live (pending) send.
async function seedBusyProject(projectId: string): Promise<void> {
  const state = await loadState();
  const ws = await loadWorkspace();
  ws.projects.list = [project(projectId)];
  const a = agent(AGENT_1, projectId);
  ws.agentsByProject[projectId] = [a];
  await state.registerAgent(a);
  state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", "2026-05-16T00:00:00Z");
}

describe("ProjectsSidebar — background activity", () => {
  it("shows a cancel control for a project with live sends", async () => {
    await seedBusyProject(PROJECT_1);
    render(ProjectsSidebar, { props: noopProps });

    expect(screen.getByTestId("project-cancel")).toBeInTheDocument();
    expect(screen.queryByTestId("project-completed")).toBeNull();
  });

  it("cancelling fires cancel_send with the send's grouped recipients", async () => {
    await seedBusyProject(PROJECT_1);
    const state = await loadState();
    // Record the backend receipt so cancelSend fires immediately (an
    // un-accepted entry would defer until recordSendAccepted).
    state.recordSendAccepted(AGENT_1, "user-1", "msg-1");

    render(ProjectsSidebar, { props: noopProps });

    await fireEvent.click(screen.getByTestId("project-cancel"));

    expect(invokeMock).toHaveBeenCalledWith("cancel_send", {
      sendId: "send-1",
      recipients: [AGENT_1],
    });
  });

  it("marks a project completed when it goes busy → idle while not active", async () => {
    await seedBusyProject(PROJECT_1);
    const state = await loadState();
    const ws = await loadWorkspace();
    ws.selection.activeProjectId = PROJECT_2; // PROJECT_1 is not being viewed

    await startActivityObserver();
    render(ProjectsSidebar, { props: noopProps });
    await tick(); // let the effect record PROJECT_1 as busy

    // The send finishes: clear the pending entry and settle to idle.
    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };

    await waitFor(() => expect(screen.getByTestId("project-completed")).toBeInTheDocument());
    expect(screen.queryByTestId("project-cancel")).toBeNull();
  });

  it("moves a completed background project to the top with a fresh timestamp", async () => {
    const state = await loadState();
    const ws = await loadWorkspace();
    const background = project(PROJECT_1);
    const foreground = {
      ...project(PROJECT_2),
      last_activity: "2026-05-20T00:00:00Z",
    };
    ws.projects.list = [foreground, background];
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a];
    await state.registerAgent(a);
    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", background.last_activity);
    ws.selection.activeProjectId = PROJECT_2;

    await startActivityObserver();
    await tick();

    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();

    render(ProjectsSidebar, { props: noopProps });
    await tick();

    const rows = screen.getAllByTestId("project-row");
    expect(rows[0]).toHaveAttribute("data-project-id", PROJECT_1);
    expect(screen.getByTestId("project-completed")).toBeInTheDocument();
    expect(ws.projects.list[0]).toMatchObject({
      id: PROJECT_1,
      last_activity: "2026-05-25T12:00:00.000Z",
    });
  });

  it("clears the completed marker when the project is selected", async () => {
    await seedBusyProject(PROJECT_1);
    const state = await loadState();
    const ws = await loadWorkspace();
    ws.selection.activeProjectId = PROJECT_2;

    await startActivityObserver();
    render(ProjectsSidebar, { props: noopProps });
    await tick();
    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await waitFor(() => expect(screen.getByTestId("project-completed")).toBeInTheDocument());

    const selectButton = screen.getByTestId("project-row").querySelector("button");
    if (!selectButton) throw new Error("expected a select button in the project row");
    await fireEvent.click(selectButton);

    await waitFor(() => expect(screen.queryByTestId("project-completed")).toBeNull());
  });

  it("hides project actions behind the completed marker until the project is selected", async () => {
    await seedBusyProject(PROJECT_1);
    const state = await loadState();
    const ws = await loadWorkspace();
    ws.selection.activeProjectId = PROJECT_2;

    await startActivityObserver();
    render(ProjectsSidebar, { props: noopProps });
    await tick();
    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };

    await waitFor(() => expect(screen.getByTestId("project-completed")).toBeInTheDocument());
    expect(screen.queryByTestId("project-actions-trigger")).toBeNull();

    const selectButton = screen.getByTestId("project-row").querySelector("button");
    if (!selectButton) throw new Error("expected a select button in the project row");
    await fireEvent.click(selectButton);

    await waitFor(() => expect(screen.queryByTestId("project-completed")).toBeNull());
    await openProjectActions();
    expect(screen.getByTestId("project-action-archive")).toBeInTheDocument();
    expect(screen.getByTestId("project-action-delete")).toBeInTheDocument();
  });

  it("updates active project activity without showing a completed marker", async () => {
    await seedBusyProject(PROJECT_1);
    const state = await loadState();
    const ws = await loadWorkspace();
    ws.selection.activeProjectId = PROJECT_1; // the user is viewing it

    await startActivityObserver();
    render(ProjectsSidebar, { props: noopProps });
    await tick();
    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();

    expect(screen.queryByTestId("project-completed")).toBeNull();
    expect(ws.projects.list[0]).toMatchObject({
      id: PROJECT_1,
      last_activity: "2026-05-25T12:00:00.000Z",
    });
  });
});

function projectIn(id: string, name: string, directory: string, archived = false): ProjectListing {
  return {
    id,
    name,
    created_at: "2026-05-16T00:00:00Z",
    directory,
    directory_available: true,
    last_activity: "2026-05-16T00:00:00Z",
    archived,
  };
}

/// Make `rename_project` echo back the renamed row (the backend's contract); all
/// other commands stay no-ops.
function mockRenameEchoes(): void {
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "rename_project") {
      const id = args?.projectId as string;
      return projectIn(id, args?.newName as string, "/work/a");
    }
    return undefined;
  });
}

async function renderWith(list: ProjectListing[]) {
  const ws = await loadWorkspace();
  ws.projects.list = list;
  render(ProjectsSidebar, { props: noopProps });
}

function rowSelectButton(index = 0): HTMLButtonElement {
  const rows = screen.getAllByTestId("project-row");
  const btn = rows[index]?.querySelector('[data-testid="project-select"]');
  if (!btn) throw new Error("expected a select button in the project row");
  return btn as HTMLButtonElement;
}

describe("ProjectsSidebar — supplemental directory tooltip", () => {
  it("uses the existing project button as the keyboard trigger", async () => {
    await renderWith([projectIn(PROJECT_1, "alpha", "/work/alpha")]);
    const select = rowSelectButton();
    expect(select.querySelector('[tabindex="0"]')).toBeNull();
    const nativeMatches = select.matches.bind(select);
    vi.spyOn(select, "matches").mockImplementation((selector: string) =>
      selector === ":focus-visible" ? true : nativeMatches(selector),
    );

    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await fireEvent.keyDown(window, { key: "Tab" });
      await fireEvent.focus(select);
      await vi.advanceTimersByTimeAsync(1100);
      expect(screen.getByTestId("tooltip-content")).toHaveTextContent("/work/alpha");
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("ProjectsSidebar — relative activity labels", () => {
  const A1 = "00000000-0000-7000-8000-0000000000r1";

  it("refreshes relative timestamps while the sidebar is mounted", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-05-25T12:00:00Z"));
    try {
      await renderWith([
        {
          ...projectIn(A1, "alpha", "/work/a"),
          last_activity: "2026-05-25T11:59:30Z",
        },
      ]);

      expect(screen.getByText("just now")).toBeInTheDocument();

      await vi.advanceTimersByTimeAsync(60_000);

      await waitFor(() => expect(screen.getByText("1m ago")).toBeInTheDocument());
    } finally {
      vi.useRealTimers();
    }
  });

  it("refreshes relative timestamps when the app becomes visible again", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-05-25T12:00:00Z"));
    try {
      await renderWith([
        {
          ...projectIn(A1, "alpha", "/work/a"),
          last_activity: "2026-05-25T11:59:30Z",
        },
      ]);
      expect(screen.getByText("just now")).toBeInTheDocument();

      vi.setSystemTime(new Date("2026-05-25T13:00:00Z"));
      fireEvent(document, new Event("visibilitychange"));

      await waitFor(() => expect(screen.getByText("1h ago")).toBeInTheDocument());
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("ProjectsSidebar — rename", () => {
  const A1 = "00000000-0000-7000-8000-0000000000a1";
  const A2 = "00000000-0000-7000-8000-0000000000a2";

  it("enters edit via double-click", async () => {
    mockRenameEchoes();
    await renderWith([projectIn(A1, "alpha", "/work/a")]);

    await fireEvent.dblClick(rowSelectButton());
    expect(await screen.findByTestId("project-rename-input")).toBeInTheDocument();
  });

  it("enters edit from the second press of a real double-click sequence", async () => {
    mockRenameEchoes();
    await renderWith([projectIn(A1, "alpha", "/work/a")]);

    const button = rowSelectButton();
    await fireEvent.click(button, { detail: 1 });
    await fireEvent.mouseDown(button, { detail: 2 });

    expect(await screen.findByTestId("project-rename-input")).toBeInTheDocument();
  });

  it("Enter commits the rename and updates the row", async () => {
    mockRenameEchoes();
    await renderWith([projectIn(A1, "alpha", "/work/a")]);

    await fireEvent.dblClick(rowSelectButton());
    const input = await screen.findByTestId("project-rename-input");
    await fireEvent.input(input, { target: { value: "renamed" } });
    await fireEvent.keyDown(input, { key: "Enter" });

    expect(invokeMock).toHaveBeenCalledWith("rename_project", {
      projectId: A1,
      newName: "renamed",
    });
    await waitFor(() => expect(screen.queryByTestId("project-rename-input")).toBeNull());
    expect(screen.getByText("renamed")).toBeInTheDocument();
  });

  it("Escape and blur cancel without persisting", async () => {
    mockRenameEchoes();
    await renderWith([projectIn(A1, "alpha", "/work/a")]);

    await fireEvent.dblClick(rowSelectButton());
    let input = await screen.findByTestId("project-rename-input");
    await fireEvent.input(input, { target: { value: "changed" } });
    await fireEvent.keyDown(input, { key: "Escape" });
    await waitFor(() => expect(screen.queryByTestId("project-rename-input")).toBeNull());

    await fireEvent.dblClick(rowSelectButton());
    input = await screen.findByTestId("project-rename-input");
    await fireEvent.input(input, { target: { value: "changed-again" } });
    await fireEvent.blur(input);
    await waitFor(() => expect(screen.queryByTestId("project-rename-input")).toBeNull());

    expect(invokeMock).not.toHaveBeenCalledWith("rename_project", expect.anything());
    expect(screen.getByText("alpha")).toBeInTheDocument();
  });

  it("an unchanged name exits edit without a round-trip", async () => {
    mockRenameEchoes();
    await renderWith([projectIn(A1, "alpha", "/work/a")]);

    await fireEvent.dblClick(rowSelectButton());
    const input = await screen.findByTestId("project-rename-input");
    await fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() => expect(screen.queryByTestId("project-rename-input")).toBeNull());
    expect(invokeMock).not.toHaveBeenCalledWith("rename_project", expect.anything());
  });

  it("disables save and flags the input on a same-directory duplicate", async () => {
    mockRenameEchoes();
    await renderWith([projectIn(A1, "alpha", "/work/a"), projectIn(A2, "beta", "/work/a")]);

    await fireEvent.dblClick(rowSelectButton()); // edits alpha (first row)
    const input = await screen.findByTestId("project-rename-input");
    await fireEvent.input(input, { target: { value: "BETA" } }); // canonical collision
    expect(screen.getByTestId("project-rename-save")).toBeDisabled();
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(input).not.toHaveAttribute("title");
  });

  it("allows a name that only collides in a different directory", async () => {
    mockRenameEchoes();
    await renderWith([projectIn(A1, "alpha", "/work/a"), projectIn(A2, "beta", "/work/b")]);

    await fireEvent.dblClick(rowSelectButton()); // edits alpha in /work/a
    const input = await screen.findByTestId("project-rename-input");
    await fireEvent.input(input, { target: { value: "beta" } }); // beta lives in /work/b
    expect(screen.getByTestId("project-rename-save")).not.toBeDisabled();
    expect(input).toHaveAttribute("aria-invalid", "false");
  });

  it("disables save on empty without showing a message", async () => {
    mockRenameEchoes();
    await renderWith([projectIn(A1, "alpha", "/work/a")]);

    await fireEvent.dblClick(rowSelectButton());
    const input = await screen.findByTestId("project-rename-input");
    await fireEvent.input(input, { target: { value: "" } });
    expect(screen.getByTestId("project-rename-save")).toBeDisabled();
    expect(input).not.toHaveAttribute("title");
  });

  it("keeps the editor open and surfaces a backend rejection", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "rename_project") throw new Error("registry locked");
      return undefined;
    });
    await renderWith([projectIn(A1, "alpha", "/work/a")]);

    await fireEvent.dblClick(rowSelectButton());
    const input = await screen.findByTestId("project-rename-input");
    await fireEvent.input(input, { target: { value: "renamed" } });
    await fireEvent.keyDown(input, { key: "Enter" });

    const err = await screen.findByTestId("project-rename-error");
    expect(err).toHaveTextContent("registry locked");
    expect(screen.getByTestId("project-rename-input")).toBeInTheDocument();
  });

  it("double-Enter commits once", async () => {
    mockRenameEchoes();
    await renderWith([projectIn(A1, "alpha", "/work/a")]);

    await fireEvent.dblClick(rowSelectButton());
    const input = await screen.findByTestId("project-rename-input");
    await fireEvent.input(input, { target: { value: "renamed" } });
    await fireEvent.keyDown(input, { key: "Enter" });
    await fireEvent.keyDown(input, { key: "Enter" });

    const renameCalls = invokeMock.mock.calls.filter((c) => c[0] === "rename_project");
    expect(renameCalls).toHaveLength(1);
  });

  it("keeps project actions available while busy but disables archive and delete", async () => {
    await seedBusyProject(PROJECT_1);
    render(ProjectsSidebar, { props: noopProps });

    expect(screen.getByTestId("project-cancel")).toBeInTheDocument();
    expect(screen.getByTestId("project-actions-trigger")).toBeInTheDocument();

    await openProjectActions();

    expect(screen.getByTestId("project-action-show-git")).not.toHaveAttribute(
      "aria-disabled",
      "true",
    );
    expect(screen.getByTestId("project-action-archive")).toHaveAttribute("aria-disabled", "true");
    expect(screen.getByTestId("project-action-delete")).toHaveAttribute("aria-disabled", "true");
  });
});

describe("ProjectsSidebar — delete", () => {
  const A1 = "00000000-0000-7000-8000-0000000000d1";
  const A2 = "00000000-0000-7000-8000-0000000000d2";

  it("Delete swaps Archive | Delete to Cancel | Confirm without calling the backend", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a")]);
    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-delete"));

    expect(screen.getByTestId("project-delete-cancel")).toBeInTheDocument();
    expect(screen.getByTestId("project-delete-confirm")).toBeInTheDocument();
    expect(screen.queryByTestId("project-action-archive")).not.toBeInTheDocument();
    expect(screen.queryByTestId("project-action-delete")).not.toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith("delete_project", expect.anything());
  });

  it("keeps project actions in the tab order", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a")]);

    expect(screen.getByTestId("project-actions-trigger")).not.toHaveAttribute("tabindex", "-1");
  });

  it("keeps the card highlighted and actions open while the menu is open", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a")]);
    const row = screen.getByTestId("project-row");
    const trigger = screen.getByTestId("project-actions-trigger");

    expect(row).toHaveAttribute("data-actions-open", "false");
    expect(trigger.className).toContain("hover:bg-active");
    expect(trigger.className).toContain("group-data-[actions-open=true]:hover:bg-control-hover");
    await openProjectActions();

    expect(row).toHaveAttribute("data-actions-open", "true");
    expect(row.className).toContain("bg-raised");

    await fireEvent.keyDown(screen.getByTestId("project-action-show-git"), { key: "Escape" });

    await waitFor(() => expect(row).toHaveAttribute("data-actions-open", "false"));
  });

  it("uses the white-surface icon hover on an active project row", async () => {
    const ws = await loadWorkspace();
    ws.selection.activeProjectId = A1;
    await renderWith([projectIn(A1, "alpha", "/work/a")]);

    const row = screen.getByTestId("project-row");
    const trigger = screen.getByTestId("project-actions-trigger");
    expect(row).toHaveAttribute("data-active", "true");
    expect(trigger.className).toContain("hover:bg-active");
    expect(trigger.className).toContain("group-data-[active=true]:hover:bg-control-hover");
  });

  it("does not restore a stale open menu after project actions unmount", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a")]);
    const ws = await loadWorkspace();
    const row = screen.getByTestId("project-row");

    await openProjectActions();
    expect(row).toHaveAttribute("data-actions-open", "true");

    ws.backgroundCompletedProjectIds[A1] = true;
    await tick();
    expect(screen.getByTestId("project-completed")).toBeInTheDocument();
    expect(screen.queryByTestId("project-actions-trigger")).not.toBeInTheDocument();

    delete ws.backgroundCompletedProjectIds[A1];
    await tick();

    expect(screen.getByTestId("project-actions-trigger")).toBeInTheDocument();
    expect(row).toHaveAttribute("data-actions-open", "false");
  });

  it("confirming deletes through the backend and removes the row", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a")]);
    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-delete"));
    await fireEvent.click(screen.getByTestId("project-delete-confirm"));

    expect(invokeMock).toHaveBeenCalledWith("delete_project", { projectId: A1 });
    await waitFor(() => expect(screen.queryByTestId("project-row")).toBeNull());
  });

  it("cancel restores the menu without deleting", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a")]);
    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-delete"));
    await fireEvent.click(screen.getByTestId("project-delete-cancel"));

    expect(screen.getByTestId("project-action-archive")).toBeInTheDocument();
    expect(screen.getByTestId("project-action-delete")).toBeInTheDocument();
    expect(screen.queryByTestId("project-delete-confirm")).not.toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith("delete_project", expect.anything());
    expect(screen.getByTestId("project-row")).toBeInTheDocument();
  });

  it("dismissing the menu cancels an armed delete", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a")]);
    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-delete"));

    await fireEvent.keyDown(screen.getByTestId("project-delete-confirm"), { key: "Escape" });

    await waitFor(() =>
      expect(screen.queryByTestId("project-delete-confirm")).not.toBeInTheDocument(),
    );
    await openProjectActions();
    expect(screen.getByTestId("project-action-archive")).toBeInTheDocument();
    expect(screen.getByTestId("project-action-delete")).toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith("delete_project", expect.anything());
  });

  it("arming another row disarms the previous row", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a"), projectIn(A2, "beta", "/work/b")]);

    await openProjectActions(0);
    await fireEvent.click(screen.getByTestId("project-action-delete"));
    expect(screen.getAllByTestId("project-delete-confirm")).toHaveLength(1);

    const secondMenu = await openProjectActions(1);
    await fireEvent.click(screen.getByTestId("project-action-delete"));
    expect(screen.getAllByTestId("project-delete-confirm")).toHaveLength(1);
    expect(secondMenu).toContainElement(screen.getByTestId("project-delete-confirm"));
  });

  it("surfaces a backend failure and keeps the project", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "delete_project") throw new Error("disk busy");
      return undefined;
    });
    await renderWith([projectIn(A1, "alpha", "/work/a")]);
    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-delete"));
    await fireEvent.click(screen.getByTestId("project-delete-confirm"));

    const ws = await loadWorkspace();
    await waitFor(() => expect(ws.projectDeletions.errors[A1]).toBe("disk busy"));
    expect(screen.getByTestId("project-row")).toBeInTheDocument();
    await openProjectActions();
    expect(screen.getByTestId("project-action-delete")).toBeInTheDocument();
  });

  it("keeps the Switchboard-only deletion copy on the delete menu item", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a")]);
    await openProjectActions();

    const deleteItem = screen.getByTestId("project-action-delete");
    expect(deleteItem).not.toHaveAttribute("title");
    await fireEvent.pointerEnter(deleteItem);
    expect(
      await screen.findByText(
        `${PROJECT_DELETE_TOOLTIP} Works even if the project's folder no longer exists.`,
        {},
        { timeout: 1_500 },
      ),
    ).toBeInTheDocument();
  });

  it("allows deleting an unavailable project (folder gone)", async () => {
    const unavailable: ProjectListing = {
      ...projectIn(A1, "alpha", "/work/a"),
      directory_available: false,
    };
    await renderWith([unavailable]);
    await openProjectActions();

    // Delete is actionable even though the project's directory is gone — it's
    // the only way to clear a stale unavailable row.
    const del = screen.getByTestId("project-action-delete");
    expect(del).not.toHaveAttribute("aria-disabled", "true");

    await fireEvent.click(del);
    await fireEvent.click(screen.getByTestId("project-delete-confirm"));
    await waitFor(() =>
      expect(invokeMock.mock.calls.some((c) => c[0] === "delete_project")).toBe(true),
    );
  });

  it("quick-deletes archived projects with pointer-leave reset and inline confirmation", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a", true)]);
    await fireEvent.click(screen.getByTestId("project-view-archived"));
    const row = screen.getByTestId("project-row");

    await fireEvent.click(screen.getByTestId("project-quick-delete"));
    expect(screen.getByTestId("project-quick-delete-cancel")).toBeInTheDocument();
    expect(screen.getByTestId("project-quick-delete-confirm")).toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith("delete_project", expect.anything());

    await fireEvent.pointerLeave(row);
    expect(screen.getByTestId("project-quick-delete")).toBeInTheDocument();
    expect(screen.queryByTestId("project-quick-delete-confirm")).not.toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("project-quick-delete"));
    await fireEvent.click(screen.getByTestId("project-quick-delete-confirm"));
    expect(invokeMock).toHaveBeenCalledWith("delete_project", { projectId: A1 });
    await waitFor(() => expect(screen.queryByTestId("project-row")).not.toBeInTheDocument());
  });
});

describe("ProjectsSidebar — Git navigation", () => {
  const G1 = "00000000-0000-7000-8000-0000000000d1";
  const G2 = "00000000-0000-7000-8000-0000000000d2";

  it("opens a project directory in editor, terminal, or Finder from the actions menu", async () => {
    await renderWith([projectIn(G1, "alpha", "/work/a")]);

    const menu = await openProjectActions();
    expect(
      Array.from(menu.querySelectorAll('[role="menuitem"]')).map((item) =>
        item.textContent?.trim(),
      ),
    ).toEqual([
      "Show in Git view",
      "Open in editor",
      "Open in terminal",
      "Reveal in Finder",
      "Archive project",
      "Delete project",
    ]);
    await fireEvent.click(screen.getByTestId("project-action-editor"));
    expect(invokeMock).toHaveBeenCalledWith("open_in_editor", { path: "/work/a" });

    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-terminal"));
    expect(invokeMock).toHaveBeenCalledWith("open_in_terminal", { path: "/work/a" });

    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-reveal"));
    expect(invokeMock).toHaveBeenCalledWith("reveal_in_finder", { path: "/work/a" });
  });

  it("reports project open action failures", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "open_in_editor") throw new Error("editor missing");
      return undefined;
    });
    await renderWith([projectIn(G1, "alpha", "/work/a")]);

    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-editor"));

    await waitFor(() =>
      expect(screen.getByTestId("project-open-error")).toHaveTextContent("editor missing"),
    );
  });

  it("ignores stale project open action failures after a newer action succeeds", async () => {
    const editor = deferred<unknown>();
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "open_in_editor") return editor.promise;
      return Promise.resolve(undefined);
    });
    await renderWith([projectIn(G1, "alpha", "/work/a")]);

    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-editor"));
    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-reveal"));

    editor.reject(new Error("editor missing"));
    await tick();

    expect(screen.queryByTestId("project-open-error")).not.toBeInTheDocument();
  });

  it("show git action reveals the project's linked branch", async () => {
    await renderWith([projectIn(G1, "alpha", "/work/a")]);

    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-show-git"));

    expect(revealProjectBranchMock).toHaveBeenCalledWith(G1, "/work/a");
    expect(screen.queryByTestId("project-git-error")).not.toBeInTheDocument();
  });

  it("show git action reports an unresolved project branch", async () => {
    revealProjectBranchMock.mockResolvedValue({ kind: "unresolved" });
    await renderWith([projectIn(G1, "alpha", "/work/a")]);

    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-show-git"));

    await waitFor(() =>
      expect(screen.getByTestId("project-git-error")).toHaveTextContent(
        "This project does not have a tracked local git branch",
      ),
    );
  });

  it("show git action reports a failed reveal", async () => {
    revealProjectBranchMock.mockResolvedValue({ kind: "failed", message: "IPC unavailable" });
    await renderWith([projectIn(G1, "alpha", "/work/a")]);

    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-show-git"));

    await waitFor(() =>
      expect(screen.getByTestId("project-git-error")).toHaveTextContent("IPC unavailable"),
    );
  });

  it("show git action ignores a superseded reveal", async () => {
    revealProjectBranchMock.mockResolvedValue({ kind: "superseded" });
    await renderWith([projectIn(G1, "alpha", "/work/a")]);

    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-show-git"));

    await waitFor(() => expect(revealProjectBranchMock).toHaveBeenCalled());
    expect(screen.queryByTestId("project-git-error")).not.toBeInTheDocument();
  });

  it("clears a git navigation error when another project is selected", async () => {
    revealProjectBranchMock.mockResolvedValue({ kind: "unresolved" });
    await renderWith([projectIn(G1, "alpha", "/work/a"), projectIn(G2, "beta", "/work/b")]);

    await openProjectActions(0);
    await fireEvent.click(screen.getByTestId("project-action-show-git"));
    await waitFor(() => expect(screen.getByTestId("project-git-error")).toBeInTheDocument());

    await fireEvent.click(screen.getByText("beta"));

    expect(screen.queryByTestId("project-git-error")).not.toBeInTheDocument();
  });
});

describe("ProjectsSidebar — archive + view toggle", () => {
  const A1 = "00000000-0000-7000-8000-0000000000b1";
  const A2 = "00000000-0000-7000-8000-0000000000b2";

  it("Active view hides archived projects; Archived view shows only them", async () => {
    await renderWith([
      projectIn(A1, "active-one", "/work/a"),
      projectIn(A2, "archived-one", "/work/a", true),
    ]);

    // Default Active view: only the non-archived row.
    let rows = screen.getAllByTestId("project-row");
    expect(rows).toHaveLength(1);
    expect(rows[0]).toHaveAttribute("data-project-id", A1);

    // Switch to Archived: only the archived row.
    await fireEvent.click(screen.getByTestId("project-view-archived"));
    rows = screen.getAllByTestId("project-row");
    expect(rows).toHaveLength(1);
    expect(rows[0]).toHaveAttribute("data-project-id", A2);
  });

  it("empty-state copy is view-aware", async () => {
    await renderWith([projectIn(A1, "active-one", "/work/a")]);
    // No archived projects → Archived view shows the archived empty message.
    await fireEvent.click(screen.getByTestId("project-view-archived"));
    expect(screen.getByText("No archived projects.")).toBeInTheDocument();
  });

  it("Archive item calls through and the row leaves the Active view", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a")]);
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === "workspace_status") return { persistable: true };
      if (cmd === "list_projects") return [projectIn(A1, "alpha", "/work/a", true)];
      return null;
    });
    await openProjectActions();
    await fireEvent.click(await screen.findByTestId("project-action-archive"));

    expect(invokeMock).toHaveBeenCalledWith("set_project_archived", {
      projectId: A1,
      archived: true,
    });
    // The (now-archived) row drops out of the default Active view.
    await waitFor(() => expect(screen.queryByTestId("project-row")).toBeNull());
  });

  it("archive button becomes Unarchive for an archived project", async () => {
    await renderWith([projectIn(A1, "alpha", "/work/a", true)]);
    await fireEvent.click(screen.getByTestId("project-view-archived"));

    await openProjectActions();
    const button = await screen.findByTestId("project-action-archive");
    expect(button).toHaveTextContent("Unarchive project");
    await fireEvent.click(button);
    expect(invokeMock).toHaveBeenCalledWith("set_project_archived", {
      projectId: A1,
      archived: false,
    });
  });

  it.each(["agent", "workflow"] as const)(
    "keeps an unopened busy legacy archive visible until its %s is stopped",
    async (kind): Promise<void> => {
      let working = true;
      const archive = { ...projectIn(A1, "alpha", "/work/a", true), archive_revision: 1 };
      const stopCommand = kind === "agent" ? "cancel_agent" : "cancel_workflow_run";
      invokeMock.mockImplementation(async (cmd) => {
        if (cmd === "workspace_status") return { persistable: true };
        if (cmd === "list_projects") return [archive];
        if (cmd === "archived_project_activity")
          return {
            busy_agents: working && kind === "agent" ? ["agent-a"] : [],
            run_id: working && kind === "workflow" ? "run-a" : null,
          };
        if (cmd === stopCommand) working = false;
        return null;
      });
      const ws = await loadWorkspace();
      await ws.loadWorkspace();
      render(ProjectsSidebar, { props: noopProps });

      expect(await screen.findByTestId("project-archived-status")).toHaveTextContent("Archived");
      await openProjectActions();
      expect(await screen.findByTestId("project-action-archive")).not.toHaveAttribute(
        "aria-disabled",
        "true",
      );
      await fireEvent.keyDown(document, { key: "Escape" });
      await fireEvent.click(screen.getByTestId("project-cancel"));
      expect(invokeMock.mock.calls.some(([cmd]) => cmd === stopCommand)).toBe(true);
      expect(invokeMock.mock.calls.some(([cmd]) => cmd === "open_project")).toBe(false);
      await waitFor(() => expect(screen.queryByTestId("project-row")).toBeNull());

      await fireEvent.click(screen.getByTestId("project-view-archived"));
      expect(await screen.findByTestId("project-row")).toHaveTextContent("alpha");
      expect(screen.queryByTestId("project-cancel")).toBeNull();
    },
  );

  it("retires a seeded archived workflow on its terminal event even during an old activity read", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const late = deferred<{ busy_agents: string[]; run_id: string }>();
      const archived = { ...project(PROJECT_1), archived: true, archive_revision: 1 };
      const run = { run_id: "run-a", workflow: "review", step: 1, total: 2 };
      let reads = 0;
      invokeMock.mockImplementation(async (cmd) => {
        if (cmd === "workspace_status") return { persistable: true };
        if (cmd === "list_projects") return [archived];
        if (cmd === "list_workflow_runs")
          return [{ ...run, steps: [], reason: null, status: "running" }];
        if (cmd === "archived_project_activity") {
          if (++reads > 1) return late.promise;
          return { busy_agents: [], run_id: "run-a" };
        }
        return null;
      });
      const ws = await loadWorkspace();
      const workflowState = await import("$lib/state/workflows.svelte");
      await ws.loadWorkspace();
      await workflowState.subscribeProjectWorkflows(PROJECT_1);
      const progress = eventListeners.get(`workflow:${PROJECT_1}`)!;
      render(ProjectsSidebar, { props: noopProps });
      await fireEvent.click(screen.getByRole("button", { name: "Stop workflow" }));
      expect(invokeMock).toHaveBeenCalledWith("cancel_workflow_run", { runId: "run-a" });
      await vi.advanceTimersByTimeAsync(500);
      expect(reads).toBe(2);
      progress({ payload: { ...run, status: "failed", reason: "fixture failure" } });
      await tick();
      expect(screen.queryByTestId("project-row")).toBeNull();

      late.resolve({ busy_agents: [], run_id: "run-a" });
      await fireEvent.click(screen.getByTestId("project-view-archived"));
      expect(screen.getByTestId("project-workflow-failed")).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Stop workflow" })).toBeNull();
      await vi.advanceTimersByTimeAsync(500);
      expect(reads).toBe(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(["queued send", "running context report"] as const)(
    "keeps a loaded archive in Active until its %s stops",
    async (kind) => {
      const state = await loadState();
      const ws = await loadWorkspace();
      const record = agent(AGENT_1, PROJECT_1);
      ws.projects.list = [{ ...project(PROJECT_1), archived: true }];
      ws.agentsByProject[PROJECT_1] = [record];
      await state.registerAgent(record);
      const channel = eventListeners.get(`agent:${AGENT_1}`)!;
      const sendId = "legacy-send";
      const messageId = "legacy-message";
      const at = record.created_at;
      if (kind === "queued send") {
        state.dispatchUserTurn(AGENT_1, "legacy-user", "pending", [], sendId, at);
        state.recordSendAccepted(AGENT_1, "legacy-user", messageId);
      } else {
        invokeMock.mockResolvedValueOnce(messageId);
        await state.dispatchContextReport(AGENT_1, sendId, "legacy-request", at);
        channel({
          payload: {
            type: "turn_start",
            turn_id: "legacy-turn",
            message_id: messageId,
            send_id: sendId,
            started_at: at,
          },
        });
        expect(state.runtimes[AGENT_1]?.context_report_request?.phase).toBe("running");
        expect(state.transcripts[AGENT_1] ?? []).toHaveLength(0);
      }
      render(ProjectsSidebar, { props: noopProps });
      expect(await screen.findByTestId("project-archived-status")).toHaveTextContent("Archived");
      await fireEvent.click(screen.getByTestId("project-cancel"));
      if (kind === "queued send") {
        expect(invokeMock).toHaveBeenCalledWith("cancel_send", { sendId, recipients: [AGENT_1] });
        channel({
          payload: {
            type: "message_cancelled",
            message_id: messageId,
            send_id: sendId,
            agent_id: AGENT_1,
            at,
          },
        });
      } else {
        expect(invokeMock).toHaveBeenCalledWith("cancel_agent", { agentId: AGENT_1 });
        channel({
          payload: {
            type: "turn_end",
            turn_id: "legacy-turn",
            outcome: { status: "cancelled", source: "user" },
            ended_at: at,
          },
        });
      }
      await tick();
      expect(screen.queryByTestId("project-row")).toBeNull();
      await fireEvent.click(screen.getByTestId("project-view-archived"));
      expect(screen.getByTestId("project-row")).toBeInTheDocument();
      expect(screen.queryByTestId("project-cancel")).toBeNull();
    },
  );

  it("on an unavailable row both Archive and Delete stay enabled", async () => {
    await renderWith([{ ...projectIn(A1, "alpha", "/work/a"), directory_available: false }]);

    await openProjectActions();
    expect(await screen.findByTestId("project-action-archive")).not.toHaveAttribute(
      "aria-disabled",
      "true",
    );
    // Delete must work for unavailable rows — it's the only way to clear a
    // project whose folder no longer exists.
    expect(screen.getByTestId("project-action-delete")).not.toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });
});

describe("ProjectsSidebar — search", () => {
  const S1 = "00000000-0000-7000-8000-0000000000c1";
  const S2 = "00000000-0000-7000-8000-0000000000c2";

  function rowIds(): string[] {
    return screen
      .queryAllByTestId("project-row")
      .map((r) => r.getAttribute("data-project-id") ?? "");
  }

  async function type(value: string): Promise<void> {
    await fireEvent.input(screen.getByTestId("project-search"), { target: { value } });
  }

  it("filters by project name, case-insensitively", async () => {
    await renderWith([projectIn(S1, "Alpha", "/work/one"), projectIn(S2, "Beta", "/work/two")]);
    await type("alp");
    expect(rowIds()).toEqual([S1]);
  });

  it("filters by directory basename (not the full path)", async () => {
    await renderWith([
      projectIn(S1, "Alpha", "/home/me/frontend"),
      projectIn(S2, "Beta", "/home/me/backend"),
    ]);
    // "me" is in both full paths but neither basename → no matches.
    await type("me");
    expect(rowIds()).toEqual([]);
    // Basename match.
    await type("front");
    expect(rowIds()).toEqual([S1]);
  });

  it("clearing the query (and the clear button) restores the list", async () => {
    await renderWith([projectIn(S1, "Alpha", "/work/one"), projectIn(S2, "Beta", "/work/two")]);
    await type("alpha");
    expect(rowIds()).toEqual([S1]);

    await fireEvent.click(screen.getByTestId("project-search-clear"));
    expect(rowIds()).toEqual([S1, S2]);
    expect(screen.queryByTestId("project-search-clear")).toBeNull(); // hidden when empty
  });

  it("composes with the Archived view", async () => {
    await renderWith([
      projectIn(S1, "alpha-active", "/work/one"),
      projectIn(S2, "alpha-archived", "/work/two", true),
    ]);
    await type("alpha");
    // Active view: only the non-archived "alpha".
    expect(rowIds()).toEqual([S1]);
    // Same query, Archived view: only the archived "alpha".
    await fireEvent.click(screen.getByTestId("project-view-archived"));
    expect(rowIds()).toEqual([S2]);
  });

  it("shows a distinct no-match state", async () => {
    await renderWith([projectIn(S1, "Alpha", "/work/one")]);
    await type("zzz");
    expect(rowIds()).toEqual([]);
    expect(screen.getByText("No projects match.")).toBeInTheDocument();
  });

  it("an empty Active view (all projects archived) says 'No active projects', not 'No projects yet'", async () => {
    // Projects exist, but all are archived → the Active view is empty without
    // being a query miss or a truly-empty workspace.
    await renderWith([projectIn(S1, "alpha", "/work/one", true)]);
    expect(rowIds()).toEqual([]);
    expect(screen.getByText("No active projects.")).toBeInTheDocument();
    expect(screen.queryByText("No projects yet.")).toBeNull();
  });

  it("an empty Archived view says 'No archived projects'", async () => {
    await renderWith([projectIn(S1, "alpha", "/work/one")]);
    await fireEvent.click(screen.getByTestId("project-view-archived"));
    expect(rowIds()).toEqual([]);
    expect(screen.getByText("No archived projects.")).toBeInTheDocument();
  });
});

describe("ProjectsSidebar — workflow run state (M5)", () => {
  async function seedProject(projectId: string): Promise<void> {
    const ws = await loadWorkspace();
    ws.projects.list = [project(projectId)];
  }

  function wfRun(over: Partial<WorkflowRunInfo> = {}): WorkflowRunInfo {
    return {
      run_id: "run-1",
      workflow: "review-and-recommend",
      step: 0,
      total: 3,
      status: "running",
      reason: null,
      steps: [],
      ...over,
    };
  }

  it("shows the running indicator from workflow state even with no live sends", async () => {
    // A workflow between steps has no live send — the row must still read busy.
    await seedProject(PROJECT_1);
    workflowRuns[PROJECT_1] = [wfRun()];
    render(ProjectsSidebar, { props: noopProps });
    await tick();

    expect(screen.getByTestId("project-cancel")).toBeInTheDocument();
    expect(screen.queryByTestId("project-workflow-failed")).toBeNull();
  });

  it("the row stop cancels the workflow run when one is running", async () => {
    await seedProject(PROJECT_1);
    workflowRuns[PROJECT_1] = [wfRun()];
    render(ProjectsSidebar, { props: noopProps });
    await tick();

    await fireEvent.click(screen.getByTestId("project-cancel"));
    expect(invokeMock).toHaveBeenCalledWith("cancel_workflow_run", { runId: "run-1" });
  });

  it("shows a failure badge (and no cancel) for a failed run", async () => {
    await seedProject(PROJECT_1);
    workflowRuns[PROJECT_1] = [wfRun({ status: "failed", step: 1, reason: "boom" })];
    render(ProjectsSidebar, { props: noopProps });
    await tick();

    expect(screen.getByTestId("project-workflow-failed")).toBeInTheDocument();
    expect(screen.queryByTestId("project-cancel")).toBeNull();
  });

  it("shows a failure badge for an interrupted run", async () => {
    await seedProject(PROJECT_1);
    workflowRuns[PROJECT_1] = [wfRun({ status: "interrupted", step: 1 })];
    render(ProjectsSidebar, { props: noopProps });
    await tick();

    expect(screen.getByTestId("project-workflow-failed")).toBeInTheDocument();
  });

  it("clears the failure badge once the run is dismissed (dropped from state)", async () => {
    await seedProject(PROJECT_1);
    workflowRuns[PROJECT_1] = [wfRun({ status: "failed" })];
    render(ProjectsSidebar, { props: noopProps });
    await tick();
    expect(screen.getByTestId("project-workflow-failed")).toBeInTheDocument();

    workflowRuns[PROJECT_1] = [];
    await tick();
    expect(screen.queryByTestId("project-workflow-failed")).toBeNull();
  });

  it("a normal live send (no workflow) still spins and cancels sends, with no failure badge", async () => {
    await seedBusyProject(PROJECT_1);
    const state = await loadState();
    state.recordSendAccepted(AGENT_1, "user-1", "msg-1");
    render(ProjectsSidebar, { props: noopProps });

    await fireEvent.click(screen.getByTestId("project-cancel"));
    expect(invokeMock).toHaveBeenCalledWith("cancel_send", {
      sendId: "send-1",
      recipients: [AGENT_1],
    });
    expect(screen.queryByTestId("project-workflow-failed")).toBeNull();
  });

  it("blocks archive but keeps delete available while a workflow runs", async () => {
    // Archive is guarded because hiding a working project is confusing, and it is
    // reversible either way. Delete must NOT be guarded: `delete_project` cancels
    // the run under a deadline and proceeds, and Stop only *requests* cancellation
    // — so gating delete on the run stopping leaves a wedged run with no disposal
    // path at all (there is no directory-removal affordance in the UI).
    await seedProject(PROJECT_1);
    workflowRuns[PROJECT_1] = [wfRun()];
    render(ProjectsSidebar, { props: noopProps });
    await tick();

    await openProjectActions();

    expect(screen.getByTestId("project-action-archive")).toHaveAttribute("aria-disabled", "true");
    expect(screen.getByTestId("project-action-delete")).not.toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });

  it("surfaces a failed workflow stop inline and clears it when the run ends", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "cancel_workflow_run") throw new Error("backend gone");
      return undefined;
    });
    await seedProject(PROJECT_1);
    workflowRuns[PROJECT_1] = [wfRun()];
    render(ProjectsSidebar, { props: noopProps });
    await tick();

    await fireEvent.click(screen.getByTestId("project-cancel"));
    const row = await screen.findByTestId("project-workflow-stop-error");
    expect(row).toHaveTextContent("backend gone");

    // The error must not outlive the run: once it terminalizes on its own, the row
    // is idle and a stale "couldn't stop" line would sit under a finished project.
    workflowRuns[PROJECT_1] = [];
    await tick();

    expect(screen.queryByTestId("project-workflow-stop-error")).toBeNull();
  });

  it("keeps the actions menu open for a completed project whose workflow restarted", async () => {
    // The menu auto-closes when the project finishes. A background-completed
    // project that has since started a workflow has *not* finished.
    await seedProject(PROJECT_1);
    const ws = await loadWorkspace();
    ws.backgroundCompletedProjectIds[PROJECT_1] = true;
    workflowRuns[PROJECT_1] = [wfRun()];
    render(ProjectsSidebar, { props: noopProps });
    await tick();

    await openProjectActions();
    await tick();

    expect(screen.getByTestId("project-actions-menu")).toBeInTheDocument();
  });

  it("shows the spinner when a retained failed run sorts ahead of a running one", async () => {
    // `handleProgress` appends an unknown running run after a retained failed one
    // until the refresh re-sorts. Selecting the running run explicitly keeps the
    // row agreeing with the idle predicate instead of flashing the failed badge.
    await seedProject(PROJECT_1);
    workflowRuns[PROJECT_1] = [
      wfRun({ run_id: "run-old", status: "failed", reason: "boom" }),
      wfRun({ run_id: "run-new", status: "running" }),
    ];
    render(ProjectsSidebar, { props: noopProps });
    await tick();

    expect(screen.getByTestId("project-cancel")).toBeInTheDocument();
    expect(screen.queryByTestId("project-workflow-failed")).toBeNull();

    await fireEvent.click(screen.getByTestId("project-cancel"));
    expect(invokeMock).toHaveBeenCalledWith("cancel_workflow_run", { runId: "run-new" });
  });

  it("catches a failed workflow-run cancel (no unhandled rejection)", async () => {
    const unhandled = vi.fn();
    process.on("unhandledRejection", unhandled);
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "cancel_workflow_run") throw new Error("backend gone");
      return undefined;
    });
    await seedProject(PROJECT_1);
    workflowRuns[PROJECT_1] = [wfRun()];
    render(ProjectsSidebar, { props: noopProps });
    await tick();

    await fireEvent.click(screen.getByTestId("project-cancel"));
    await screen.findByTestId("project-workflow-stop-error");

    expect(unhandled).not.toHaveBeenCalled();
    process.off("unhandledRejection", unhandled);
  });
});

describe("ProjectsSidebar — locate folder", () => {
  const A1 = "00000000-0000-7000-8000-0000000000l1";
  const A2 = "00000000-0000-7000-8000-0000000000l2";

  function unavailable(id: string, name: string, directory: string): ProjectListing {
    return { ...projectIn(id, name, directory), directory_available: false };
  }

  it("offers Locate folder only for a project whose folder is missing", async () => {
    await renderWith([unavailable(A1, "alpha", "/work/a"), projectIn(A2, "beta", "/work/b")]);

    const missing = await openProjectActions(0);
    expect(missing.querySelector('[data-testid="project-action-locate"]')).not.toBeNull();
    await fireEvent.keyDown(document.body, { key: "Escape" });

    const healthy = await openProjectActions(1);
    expect(healthy.querySelector('[data-testid="project-action-locate"]')).toBeNull();
  });

  it("hands the repair to the app with the row's project, and runs nothing itself", async () => {
    await renderWith([unavailable(A1, "alpha", "/work/a")]);
    await openProjectActions();
    await fireEvent.click(screen.getByTestId("project-action-locate"));

    expect(onLocateFolderMock).toHaveBeenCalledWith(expect.objectContaining({ id: A1 }));
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "set_project_directory")).toBe(false);
  });

  it("disables the item while that project's repair is in flight", async () => {
    const ws = await loadWorkspace();
    ws.projectRelocations.pending[A1] = true;
    await renderWith([unavailable(A1, "alpha", "/work/a")]);
    await openProjectActions();

    const item = screen.getByTestId("project-action-locate");
    expect(item).toHaveAttribute("aria-disabled", "true");
    await fireEvent.click(item);
    expect(onLocateFolderMock).not.toHaveBeenCalled();
  });
});
