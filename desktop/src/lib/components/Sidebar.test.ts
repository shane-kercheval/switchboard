import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { render, screen, fireEvent, waitFor, within } from "@testing-library/svelte";
import { tick } from "svelte";
import type {
  AgentRecord,
  AgentSelectionChanges,
  ConversationItem,
  NormalizedEvent,
  ProjectListing,
  WorkflowRunInfo,
} from "$lib/types";
import type { Turn } from "$lib/state/types";
import { DEFAULT_AGENT_SELECTIONS } from "$lib/agentSelection";
// Static import so the component-tree transform happens at module collection,
// not inside the first test's timeout (cold CI transforms have no vite cache).
// `vi.mock` is hoisted above imports, so the mocks below still apply.
import Sidebar from "./Sidebar.svelte";

// No model agy offers today lacks an effort axis, but the pickers still handle
// one (agy 1.1.19 offered two), so these tests add one to the model table.
vi.mock("$lib/antigravityModels.json", async (importOriginal) =>
  (await import("../../../tests/fixtures/antigravityModels")).withStandIns(importOriginal),
);

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => vi.fn()),
}));

// The inline rename editor commits through the workspace state's `renameAgent`;
// inline row actions remove agents through the same module. `$lib/state/index.svelte`
// (the real module the other suites drive) does not import either, so these
// mocks are orthogonal.
const renameAgentMock = vi.fn<(id: string, name: string) => Promise<void>>();
const removeAgentMock = vi.fn<(id: string) => Promise<void>>();
const setAgentSelectionMock =
  vi.fn<(id: string, changes: AgentSelectionChanges) => Promise<void>>();
const reorderAgentsMock = vi.fn<(projectId: string, orderedIds: string[]) => Promise<void>>();
const forkAgentWithoutSendingMock = vi.fn<(sourceId: string) => Promise<AgentRecord>>();
const retryAgentHistoryMock = vi.fn<(agentId: string) => Promise<void>>();
const historyRetryBlockMock = vi.fn<(agent: AgentRecord) => string | null>();
// The fork conditions the card shares with the compose box read the project's
// folder and history-load state from here. A test about either sets it.
const workspaceProjects = vi.hoisted(() => ({ list: [] as ProjectListing[] }));
// The real, reactive `conversations` store rather than a plain object: the
// context bar derives its newest compaction from it, and a test about history
// arriving after the sidebar is on screen needs the sidebar to notice.
vi.mock("$lib/state/workspace.svelte", async (importOriginal) => ({
  conversations: (await importOriginal<typeof import("$lib/state/workspace.svelte")>())
    .conversations,
  renameAgent: (id: string, name: string) => renameAgentMock(id, name),
  removeAgent: (id: string) => removeAgentMock(id),
  setAgentSelection: (id: string, changes: AgentSelectionChanges) =>
    setAgentSelectionMock(id, changes),
  reorderAgents: (projectId: string, orderedIds: string[]) =>
    reorderAgentsMock(projectId, orderedIds),
  forkAgentWithoutSending: (sourceId: string) => forkAgentWithoutSendingMock(sourceId),
  retryAgentHistory: (agentId: string) => retryAgentHistoryMock(agentId),
  historyRetryBlock: (agent: AgentRecord) => historyRetryBlockMock(agent),
  projects: workspaceProjects,
}));
const workspaceConversations = (await import("$lib/state/workspace.svelte")).conversations;

const agentSessionInfoMock = vi.fn();
const openSessionFileMock = vi.fn();
const resumeAgentInTerminalMock = vi.fn<(id: string) => Promise<void>>();
const compactAgentMock = vi.fn<(agentId: string, sendId: string) => Promise<string>>();
const contextReportAgentMock = vi.fn<(agentId: string, sendId: string) => Promise<string>>();
vi.mock("$lib/api", () => ({
  agentSessionInfo: (id: string) => agentSessionInfoMock(id),
  openSessionFile: async (id: string, asCopy: boolean) => {
    await openSessionFileMock(id, asCopy);
  },
  resumeAgentInTerminal: (id: string) => resumeAgentInTerminalMock(id),
  cancelAgent: vi.fn(),
  cancelSend: vi.fn(),
  cancelTurn: vi.fn(),
  compactAgent: (agentId: string, sendId: string) => compactAgentMock(agentId, sendId),
  contextReportAgent: (agentId: string, sendId: string) => contextReportAgentMock(agentId, sendId),
}));

const copyTextMock = vi.fn<(t: string) => Promise<void>>();
vi.mock("$lib/native", () => ({
  copyText: (t: string) => copyTextMock(t),
}));

function deferred<T = void>(): {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
} {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((r, fail) => {
    resolve = r;
    reject = fail;
  });
  return { promise, resolve, reject };
}

async function loadState() {
  return await import("$lib/state/index.svelte");
}

const usage = await import("$lib/state/harnessUsage.svelte");

/// Open an agent's detail card. Cards default to collapsed, so a test asserting
/// anything behind one says so explicitly rather than relying on the default.
async function expandCard(agentId: string): Promise<void> {
  const { layout } = await import("$lib/layout.svelte");
  layout.setAgentCardCollapsed(PROJECT_ID, agentId, false);
}

async function openAgentActions(index = 0): Promise<HTMLElement> {
  const triggers = await screen.findAllByTestId("agent-actions-trigger");
  const trigger = triggers.at(index);
  if (trigger === undefined) throw new Error("expected agent actions trigger");
  await fireEvent.click(trigger);
  const menus = await screen.findAllByTestId("agent-actions-menu");
  const menu = menus.at(-1);
  if (menu === undefined) throw new Error("expected agent actions menu");
  return menu;
}

/// A unix-epoch-seconds timestamp `deltaSeconds` from now — payloads use
/// real-now-relative resets so the "is this window still in the future?" gate is
/// exercised deterministically (a fixed epoch would drift past `now` and flip the
/// test's meaning over time).
function epochFromNow(deltaSeconds: number): number {
  return Math.floor(Date.now() / 1000) + deltaSeconds;
}

const PROJECT_ID = "00000000-0000-7000-8000-0000000000ff";

const CLAUDE_AGENT: AgentRecord = {
  id: "00000000-0000-7000-8000-000000000aaa",
  project_id: "00000000-0000-7000-8000-0000000000ff",
  name: "alice",
  harness: "claude_code",
  session_locator: { uuid: "00000000-0000-7000-8000-000000000001" },
  model: null,
  effort: null,
  model_choices: [],
  effort_choices: [],
  compaction_limit: "1m",
  created_at: "2026-05-16T00:00:00Z",
};
const CODEX_AGENT: AgentRecord = {
  id: "00000000-0000-7000-8000-000000000bbb",
  project_id: "00000000-0000-7000-8000-0000000000ff",
  name: "bob",
  harness: "codex",
  session_locator: null,
  model: null,
  effort: null,
  model_choices: [],
  effort_choices: [],
  compaction_limit: "auto",
  created_at: "2026-05-16T00:00:01Z",
};

const ANTIGRAVITY_AGENT: AgentRecord = {
  id: "00000000-0000-7000-8000-000000000ddd",
  project_id: "00000000-0000-7000-8000-0000000000ff",
  name: "ada",
  harness: "antigravity",
  session_locator: { uuid: "00000000-0000-7000-8000-000000000003" },
  model: null,
  effort: null,
  model_choices: [],
  effort_choices: [],
  compaction_limit: null,
  created_at: "2026-05-16T00:00:03Z",
};

beforeEach(() => {
  vi.clearAllMocks();
  renameAgentMock.mockResolvedValue(undefined);
  removeAgentMock.mockResolvedValue(undefined);
  setAgentSelectionMock.mockResolvedValue(undefined);
  reorderAgentsMock.mockResolvedValue(undefined);
  agentSessionInfoMock.mockResolvedValue({ session_file: null, resume_command: null });
  openSessionFileMock.mockReset();
  resumeAgentInTerminalMock.mockReset();
  resumeAgentInTerminalMock.mockResolvedValue(undefined);
  copyTextMock.mockReset();
  copyTextMock.mockResolvedValue(undefined);
  compactAgentMock.mockReset();
  compactAgentMock.mockResolvedValue("00000000-0000-7000-8000-00000000c003");
  contextReportAgentMock.mockReset();
  contextReportAgentMock.mockResolvedValue("00000000-0000-7000-8000-00000000d0aa");
  forkAgentWithoutSendingMock.mockReset();
  retryAgentHistoryMock.mockReset();
  retryAgentHistoryMock.mockResolvedValue(undefined);
  historyRetryBlockMock.mockReset();
  historyRetryBlockMock.mockReturnValue(null);
  workspaceProjects.list = [];
  for (const key of Object.keys(workspaceConversations)) delete workspaceConversations[key];
  // A project whose history has loaded, the normal state of an open project.
  workspaceConversations[PROJECT_ID] = { items: [], status: "complete" };
});

beforeEach(async () => {
  // Reset up front, not in afterEach — vitest afterEach hooks run LIFO, ahead
  // of testing-library's auto-cleanup, so a teardown reset would mutate pane
  // state under the still-mounted previous component.
  (await import("$lib/state/transcriptPanes.svelte"))._testing.reset();
  (await import("$lib/state/recipientSelection.svelte"))._testing.reset();
  (await import("$lib/layout.svelte"))._testing.reset();
  // A compose claim is project-scoped and outlives its component.
  (await import("$lib/state/composeOperations.svelte"))._testing.reset();
  (await import("$lib/state/workflows.svelte"))._testing.reset();
});

afterEach(async () => {
  const { _testing } = await loadState();
  _testing.reset();
});

describe("Sidebar", () => {
  it("renders one row per agent with name and harness icon", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });

    const rows = screen.getAllByTestId("sidebar-agent");
    expect(rows).toHaveLength(2);
    expect(rows[0]).toHaveAttribute("data-agent-id", CLAUDE_AGENT.id);
    expect(rows[1]).toHaveAttribute("data-agent-id", CODEX_AGENT.id);

    const icons = screen.getAllByTestId("agent-harness-icon");
    expect(icons[0]).toHaveAttribute("alt", "Claude");
    expect(icons[1]).toHaveAttribute("alt", "Codex");
    expect(icons[0]!.parentElement).toHaveClass("rounded-full", "overflow-hidden");
    expect(screen.getAllByTestId("sidebar-agent")[0]).toHaveClass("rounded-lg");
  });

  it("outlines only the agents selected to receive the draft", async () => {
    const selection = await import("$lib/state/recipientSelection.svelte");
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });

    const cards = screen.getAllByTestId("sidebar-agent");
    expect(cards[0]).toHaveAttribute("data-recipient-selected", "false");
    expect(cards[1]).toHaveAttribute("data-recipient-selected", "false");

    selection.setRecipients(PROJECT_ID, [CLAUDE_AGENT.id]);
    await waitFor(() => expect(cards[0]).toHaveAttribute("data-recipient-selected", "true"));
    expect(cards[0]).toHaveClass("ring-accent", "ring-1", "hover:ring-accent");
    expect(cards[1]).toHaveAttribute("data-recipient-selected", "false");
    expect(cards[1]).not.toHaveClass("ring-accent");

    selection.setRecipients(PROJECT_ID, [CODEX_AGENT.id]);
    await waitFor(() => expect(cards[1]).toHaveAttribute("data-recipient-selected", "true"));
    expect(cards[0]).toHaveAttribute("data-recipient-selected", "false");
  });

  it("renders empty-state message when no agents", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [] } });
    expect(screen.queryAllByTestId("sidebar-agent")).toHaveLength(0);
    expect(screen.getByText(/no agents/i)).toBeInTheDocument();
  });

  // The card's status line (working, waiting, last turn failed) is covered in
  // AgentCardStatus.test.ts; this suite covers the collapsible detail card.

  it("collapses an agent's detail card when its non-control surface is clicked", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 100,
          output_tokens: 20,
          context_input_tokens: 100,
          context_tokens_after_turn: 120,
          context_window: 200_000,
        },
      },
    ];
    const runtime = state.runtimes[CLAUDE_AGENT.id];
    if (runtime === undefined) throw new Error("unreachable");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...runtime,
      meta: {
        model: "claude-sonnet-4-6",
        harness_version: "2.1.274",
        inventory: { skills: [{ name: "debug" }] },
      },
    };

    // Collapsed is the default, so the card is opened before the toggle is
    // exercised in the other direction.
    await expandCard(CLAUDE_AGENT.id);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    // Context remains visible in both full and compact card states.
    expect(screen.getByTestId("agent-context-bar")).toBeInTheDocument();
    expect(screen.getByTestId("agent-meta")).toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("sidebar-agent"));
    expect(screen.getByTestId("sidebar-agent")).toHaveAttribute("data-collapsed", "true");
    expect(screen.getByTestId("agent-context-bar")).toBeInTheDocument();
    expect(screen.getByTestId("agent-selection-default")).toBeInTheDocument();
    expect(screen.queryByTestId("agent-meta")).toBeNull();

    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-action-collapse"));
    expect(screen.getByTestId("agent-context-bar")).toBeInTheDocument();
    expect(screen.getByTestId("agent-meta")).toBeInTheDocument();

    const card = screen.getByTestId("sidebar-agent");
    card.focus();
    await fireEvent.keyDown(card, { key: " " });
    expect(card).toHaveAttribute("data-collapsed", "true");
    expect(screen.getByTestId("agent-context-bar")).toBeInTheDocument();
  });

  it("restores each project's collapsed cards after switching projects and reloading", async () => {
    const state = await loadState();
    const { _testing: layoutTesting } = await import("$lib/layout.svelte");
    await state.registerAgent(CLAUDE_AGENT);

    const first = render(Sidebar, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] },
    });
    // Expanding is the per-project exception the store records; the default it
    // departs from is collapsed.
    await fireEvent.click(screen.getByTestId("agent-collapse-toggle"));
    expect(screen.getByTestId("sidebar-agent")).toHaveAttribute("data-collapsed", "false");
    first.unmount();

    const otherProject = render(Sidebar, {
      props: { projectId: "project-b", agents: [CLAUDE_AGENT] },
    });
    expect(screen.getByTestId("sidebar-agent")).toHaveAttribute("data-collapsed", "true");
    otherProject.unmount();

    layoutTesting.reloadFromStorage();
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    expect(screen.getByTestId("sidebar-agent")).toHaveAttribute("data-collapsed", "false");
  });

  it("does not collapse the card when a click completes text selection", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await expandCard(CLAUDE_AGENT.id);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const selection = vi.spyOn(window, "getSelection").mockReturnValue({
      isCollapsed: false,
    } as Selection);

    const card = screen.getByTestId("sidebar-agent");
    await fireEvent.click(card);
    expect(card).toHaveAttribute("data-collapsed", "false");
    selection.mockRestore();
  });

  it("puts no quota cell on the agent card, whatever the runtime still carries", async () => {
    // The card's usage block and its collapsed-card warning line are both gone:
    // a quota belongs to the harness account, and drawing it per agent is what
    // made sibling cards disagree. Pinned as an invariant because this is the
    // third time this surface has been reworked — a re-added per-agent cell
    // should fail here rather than ship.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    // A real reading is on record for this agent's harness, so the card has
    // something it *could* draw and still must not.
    usage.observeUsage("claude_code", {
      payload: {
        status: "allowed_warning",
        rateLimitType: "seven_day",
        surpassedThreshold: 0.75,
        isUsingOverage: true,
        overageResetsAt: epochFromNow(6 * 86400),
        unifiedWindows: {
          seven_day: { utilization: 0.91, resetsAt: epochFromNow(5 * 86400) },
        },
      },
      observed_at: new Date().toISOString(),
    });

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    expect(screen.queryByTestId("agent-compact-warnings")).toBeNull();
    expect(screen.queryByTestId("agent-usage-window")).toBeNull();
    expect(screen.queryByTestId("agent-rate-limit-claude")).toBeNull();
    expect(screen.queryByTestId("agent-overage")).toBeNull();

    await fireEvent.click(screen.getByTestId("agent-collapse-toggle"));
    expect(screen.queryByTestId("agent-compact-warnings")).toBeNull();
  });

  it("renders the harness icon and a hover-revealed actions menu trigger", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    agentSessionInfoMock.mockResolvedValue({
      session_file: "/sessions/alice.jsonl",
      resume_command: "cd '/proj' && claude --resume abc --dangerously-skip-permissions",
    });

    await expandCard(CLAUDE_AGENT.id);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("agent-harness-icon")).toBeInTheDocument();
    const trigger = screen.getByTestId("agent-actions-trigger");
    // Collapsed to zero width rather than merely invisible: an invisible button
    // still reserves its gutter, and that gutter was clipping agent names.
    expect(trigger).toHaveClass("w-0");
    expect(trigger).toHaveClass("group-hover:w-[26px]");

    const menu = await openAgentActions();
    expect(await screen.findByTestId("agent-action-resume")).toBeInTheDocument();
    expect(screen.getByTestId("agent-action-open-session")).toBeInTheDocument();
    expect(screen.getByTestId("agent-selection-settings")).toBeInTheDocument();
    expect(
      Array.from(menu.querySelectorAll('[role="menuitem"]')).map((item) =>
        item.textContent?.trim(),
      ),
    ).toEqual([
      "Rename",
      "Collapse",
      "Context breakdown…",
      "Compact context",
      "Resume in terminal",
      "Open session file",
      "Model settings…",
      "Delete agent",
    ]);
    expect(menu.querySelectorAll('[role="menuitem"] svg')).toHaveLength(8);
  });

  it("shows only currently available menu actions", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.dispatchUserTurn(CLAUDE_AGENT.id, "user-1", "go", [], "send-1", "2026-05-16T00:00:00Z");
    agentSessionInfoMock.mockResolvedValue({
      session_file: "/sessions/alice.jsonl",
      resume_command: "cd '/proj' && claude --resume abc --dangerously-skip-permissions",
    });

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await openAgentActions();
    expect(screen.getByTestId("agent-action-stop")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId("agent-action-resume")).toBeInTheDocument());
    expect(screen.getByTestId("agent-action-open-session")).toBeInTheDocument();
    expect(screen.queryByTestId("agent-action-remove")).toBeNull();
  });

  it("opens session-backed menu actions when session info is available", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    agentSessionInfoMock.mockResolvedValue({
      session_file: "/sessions/alice.jsonl",
      resume_command: "cd '/proj' && claude --resume abc --dangerously-skip-permissions",
    });

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await openAgentActions();
    expect(await screen.findByTestId("agent-action-open-session")).toHaveTextContent(
      "Open session file",
    );
    await fireEvent.click(screen.getByTestId("agent-action-open-session"));
    expect(openSessionFileMock).toHaveBeenCalledWith(CLAUDE_AGENT.id, false);

    await openAgentActions();
    await fireEvent.click(screen.getByTestId("agent-action-resume"));
    await waitFor(() => expect(screen.getByTestId("resume-panel")).toBeInTheDocument());
    expect(await screen.findByTestId("resume-command")).toHaveTextContent("claude --resume abc");

    await fireEvent.click(screen.getByTestId("resume-copy"));
    expect(copyTextMock).toHaveBeenCalledWith(
      "cd '/proj' && claude --resume abc --dangerously-skip-permissions",
    );

    await fireEvent.click(screen.getByTestId("resume-run-terminal"));
    await waitFor(() => expect(resumeAgentInTerminalMock).toHaveBeenCalledWith(CLAUDE_AGENT.id));
    await waitFor(() => expect(screen.queryByTestId("resume-panel")).toBeNull());
  });

  it("keeps the resume dialog open and shows a terminal launch failure", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    agentSessionInfoMock.mockResolvedValue({
      session_file: "/sessions/alice.jsonl",
      resume_command: "cd '/proj' && claude --resume abc --dangerously-skip-permissions",
    });
    resumeAgentInTerminalMock.mockRejectedValue(new Error("Terminal automation was denied"));

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-action-resume"));
    await screen.findByTestId("resume-command");
    await fireEvent.click(screen.getByTestId("resume-run-terminal"));

    expect(await screen.findByTestId("resume-launch-error")).toHaveTextContent(
      "Terminal automation was denied",
    );
    expect(screen.getByTestId("resume-panel")).toBeInTheDocument();
  });

  it("shows the resume command for the limit the agent has now, and none until it is known", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const command = (extra: string) => ({
      session_file: "/sessions/alice.jsonl",
      resume_command: `cd '/proj' && claude --resume abc --dangerously-skip-permissions${extra}`,
    });
    agentSessionInfoMock.mockResolvedValue(command(" --autocompact 1000000"));
    const { rerender } = render(Sidebar, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] },
    });
    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-action-resume"));
    expect(await screen.findByTestId("resume-command")).toHaveTextContent("--autocompact 1000000");
    await fireEvent.click(screen.getByTestId("dialog-close"));

    await rerender({ agents: [{ ...CLAUDE_AGENT, compaction_limit: "auto" }] });
    let answer!: (info: ReturnType<typeof command>) => void;
    agentSessionInfoMock.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-action-resume"));

    expect(await screen.findByTestId("resume-command-unavailable")).toHaveTextContent("Loading");
    expect(screen.queryByTestId("resume-command")).toBeNull();
    expect(screen.getByTestId("resume-copy")).toBeDisabled();
    expect(screen.getByTestId("resume-run-terminal")).toBeDisabled();

    answer(command(""));
    expect(await screen.findByTestId("resume-command")).not.toHaveTextContent("--autocompact");
    await fireEvent.click(screen.getByTestId("resume-copy"));
    expect(copyTextMock).toHaveBeenLastCalledWith(command("").resume_command);
    expect(screen.getByTestId("resume-run-terminal")).toBeEnabled();
  });

  it("ignores a resume command that arrives after its dialog closed, and shows a failed fetch", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    agentSessionInfoMock.mockResolvedValue({
      session_file: "/sessions/alice.jsonl",
      resume_command: "stale",
    });
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    let answer!: (info: { session_file: string; resume_command: string }) => void;
    await openAgentActions();
    const resume = await screen.findByTestId("agent-action-resume");
    agentSessionInfoMock.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    await fireEvent.click(resume);
    await fireEvent.click(await screen.findByTestId("dialog-close"));

    agentSessionInfoMock.mockRejectedValue(new Error("the project folder is gone"));
    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-action-resume"));
    await waitFor(() =>
      expect(screen.getByTestId("resume-command-unavailable")).toHaveTextContent(
        "Couldn't get the command: the project folder is gone",
      ),
    );
    answer({ session_file: "/sessions/alice.jsonl", resume_command: "stale" });
    await tick();
    expect(screen.queryByTestId("resume-command")).toBeNull();
    expect(screen.getByTestId("resume-copy")).toBeDisabled();
    expect(screen.getByTestId("resume-run-terminal")).toBeDisabled();
  });

  it("says so when the agent no longer has a session to resume", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    agentSessionInfoMock.mockResolvedValue({
      session_file: "/sessions/alice.jsonl",
      resume_command: "resume alice",
    });
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await openAgentActions();
    const resume = await screen.findByTestId("agent-action-resume");
    agentSessionInfoMock.mockResolvedValue({ session_file: null, resume_command: null });
    await fireEvent.click(resume);

    await waitFor(() =>
      expect(screen.getByTestId("resume-command-unavailable")).toHaveTextContent(
        "Couldn't get the command: This agent has no session to resume.",
      ),
    );
    expect(screen.getByTestId("resume-copy")).toBeDisabled();
    expect(screen.getByTestId("resume-run-terminal")).toBeDisabled();
  });

  it("does not show one agent's late resume command in another agent's dialog", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    const info = (name: string) => ({
      session_file: `/sessions/${name}.jsonl`,
      resume_command: `resume ${name}`,
    });
    agentSessionInfoMock.mockImplementation(async (id: string) =>
      info(id === CLAUDE_AGENT.id ? "alice" : "bob"),
    );
    render(Sidebar, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });
    await openAgentActions(0);
    const resumeAlice = await screen.findByTestId("agent-action-resume");
    let answerAlice!: (value: ReturnType<typeof info>) => void;
    let answerBob!: (value: ReturnType<typeof info>) => void;
    agentSessionInfoMock.mockImplementation(
      (id: string) =>
        new Promise((resolve) => {
          if (id === CLAUDE_AGENT.id) answerAlice = resolve;
          else answerBob = resolve;
        }),
    );
    await fireEvent.click(resumeAlice);
    await fireEvent.click(await screen.findByTestId("dialog-close"));
    await openAgentActions(1);
    await fireEvent.click(await screen.findByTestId("agent-action-resume"));

    answerAlice(info("alice"));
    await tick();
    expect(screen.queryByTestId("resume-command")).toBeNull();
    expect(screen.getByTestId("resume-copy")).toBeDisabled();

    answerBob(info("bob"));
    expect(await screen.findByTestId("resume-command")).toHaveTextContent("resume bob");
  });

  it("says a session file Codex has compressed opens as a copy", async () => {
    // The editor gets a decompressed copy, which won't update as the agent
    // keeps working, so the item mustn't promise the file itself.
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    agentSessionInfoMock.mockResolvedValue({
      session_file: "/sessions/rollout-x.jsonl.zst",
      session_file_compressed: true,
      resume_command: null,
    });

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });
    await openAgentActions();

    expect(await screen.findByTestId("agent-action-open-session")).toHaveTextContent(
      "Open copy of session file",
    );
    // The click asks for a copy outright, so a reply that has since restored
    // the plain file can't turn this item into opening the live file.
    await fireEvent.click(screen.getByTestId("agent-action-open-session"));
    expect(openSessionFileMock).toHaveBeenCalledWith(CODEX_AGENT.id, true);
  });

  it("shows why a session file couldn't be opened", async () => {
    // A compressed file that doesn't decode fails backend-side; without this
    // the menu item would look like it did nothing.
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    agentSessionInfoMock.mockResolvedValue({
      session_file: "/sessions/rollout-x.jsonl.zst",
      session_file_compressed: true,
      resume_command: null,
    });
    openSessionFileMock.mockRejectedValue(
      new Error("reading /sessions/rollout-x.jsonl.zst: Unknown frame descriptor"),
    );

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });
    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-action-open-session"));

    expect(await screen.findByTestId("agent-open-session-error")).toHaveTextContent(
      "Couldn't open session file: reading /sessions/rollout-x.jsonl.zst: Unknown frame descriptor",
    );
  });

  it("does not let a closed dialog's pending launch affect another agent", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    agentSessionInfoMock.mockImplementation(async (id: string) => ({
      session_file: `/sessions/${id}.jsonl`,
      resume_command: id === CLAUDE_AGENT.id ? "resume alice" : "resume bob",
    }));
    let rejectLaunch!: (reason: unknown) => void;
    const pendingLaunch = new Promise<void>((_resolve, reject) => {
      rejectLaunch = reject;
    });
    resumeAgentInTerminalMock.mockReturnValue(pendingLaunch);

    render(Sidebar, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    await openAgentActions(0);
    await fireEvent.click(await screen.findByTestId("agent-action-resume"));
    await screen.findByTestId("resume-command");
    await fireEvent.click(screen.getByTestId("resume-run-terminal"));
    expect(resumeAgentInTerminalMock).toHaveBeenCalledTimes(1);

    await fireEvent.click(screen.getByTestId("dialog-close"));
    await openAgentActions(1);
    await fireEvent.click(await screen.findByTestId("agent-action-resume"));
    expect(await screen.findByTestId("resume-command")).toHaveTextContent("resume bob");
    expect(screen.getByTestId("resume-run-terminal")).toBeDisabled();

    rejectLaunch(new Error("alice launch failed late"));
    await waitFor(() => expect(screen.getByTestId("resume-run-terminal")).toBeEnabled());
    expect(screen.getByTestId("resume-panel")).toBeInTheDocument();
    expect(screen.getByTestId("resume-command")).toHaveTextContent("resume bob");
    expect(screen.queryByTestId("resume-launch-error")).toBeNull();
    expect(resumeAgentInTerminalMock).toHaveBeenCalledTimes(1);
  });

  it("omits session-backed actions when no session is bound", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    agentSessionInfoMock.mockResolvedValue({ session_file: null, resume_command: null });

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await waitFor(() => expect(agentSessionInfoMock).toHaveBeenCalledWith(CLAUDE_AGENT.id));
    await openAgentActions();
    expect(screen.queryByTestId("agent-action-resume")).toBeNull();
    expect(screen.queryByTestId("agent-action-open-session")).toBeNull();
    expect(screen.getByTestId("agent-action-remove")).toBeInTheDocument();
  });

  it("refetches empty session info on row hover so new session actions can appear", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    agentSessionInfoMock
      .mockResolvedValueOnce({ session_file: null, resume_command: null })
      .mockResolvedValueOnce({
        session_file: "/sessions/alice.jsonl",
        resume_command: "cd '/proj' && claude --resume abc --dangerously-skip-permissions",
      });

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await waitFor(() => expect(agentSessionInfoMock).toHaveBeenCalledTimes(1));
    await openAgentActions();
    expect(screen.queryByTestId("agent-action-resume")).toBeNull();
    expect(screen.queryByTestId("agent-action-open-session")).toBeNull();

    await fireEvent.pointerEnter(screen.getByTestId("sidebar-agent"));

    await waitFor(() => expect(agentSessionInfoMock).toHaveBeenCalledTimes(2));
    expect(await screen.findByTestId("agent-action-resume")).toBeInTheDocument();
    expect(screen.getByTestId("agent-action-open-session")).toBeInTheDocument();
  });

  it("remove swaps menu actions to Cancel | Confirm and pointer leave disarms it", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await openAgentActions();
    await fireEvent.click(screen.getByTestId("agent-action-remove"));
    expect(screen.getByTestId("agent-remove-cancel")).toBeInTheDocument();
    expect(screen.getByTestId("agent-remove-confirm")).toBeInTheDocument();
    expect(screen.queryByTestId("agent-action-remove")).toBeNull();

    await fireEvent.pointerLeave(screen.getByTestId("sidebar-agent"));

    expect(screen.getByTestId("agent-action-remove")).toBeInTheDocument();
    expect(screen.queryByTestId("agent-remove-confirm")).not.toBeInTheDocument();
    expect(removeAgentMock).not.toHaveBeenCalled();
  });

  it("warns on delete that responses are removed from the conversation", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await openAgentActions();
    const deleteItem = screen.getByTestId("agent-action-remove");
    expect(deleteItem).not.toHaveAttribute("title");
    await fireEvent.pointerEnter(deleteItem);
    expect(
      await screen.findByText(
        "Deletes Switchboard's files for this agent; underlying session files are kept, and its responses are removed from the conversation.",
        {},
        { timeout: 1_500 },
      ),
    ).toBeInTheDocument();
  });

  it("confirming remove calls removeAgent and failures keep the row", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    removeAgentMock.mockRejectedValueOnce(new Error("registry locked"));

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await openAgentActions();
    await fireEvent.click(screen.getByTestId("agent-action-remove"));
    await fireEvent.click(screen.getByTestId("agent-remove-confirm"));

    expect(removeAgentMock).toHaveBeenCalledWith(CLAUDE_AGENT.id);
    const err = await screen.findByTestId("agent-remove-error");
    expect(err).toHaveTextContent("registry locked");
    expect(screen.getByTestId("sidebar-agent")).toBeInTheDocument();
  });

  it("expand-all opens every agent's details; toggling again collapses them", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 100,
          output_tokens: 20,
          context_input_tokens: 100,
          context_tokens_after_turn: 120,
          context_window: 200_000,
        },
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });

    expect(screen.getByTestId("agent-context-bar")).toBeInTheDocument();

    // Cards start collapsed, so the control offers the opposite action first.
    const toggleAll = screen.getByTestId("sidebar-toggle-all");
    expect(toggleAll).toHaveAccessibleName("Expand all agents");
    await fireEvent.click(toggleAll);
    expect(
      screen.getAllByTestId("sidebar-agent").every((card) => card.dataset.collapsed === "false"),
    ).toBe(true);
    expect(screen.getByTestId("agent-context-bar")).toBeInTheDocument();
    expect(toggleAll).toHaveAccessibleName("Collapse all agents");

    await fireEvent.click(toggleAll);
    expect(
      screen.getAllByTestId("sidebar-agent").every((card) => card.dataset.collapsed === "true"),
    ).toBe(true);
    // Context stays visible in both states — the one cell collapsing keeps.
    expect(screen.getByTestId("agent-context-bar")).toBeInTheDocument();
    expect(toggleAll).toHaveAccessibleName("Expand all agents");
  });

  it("does not render a per-agent cost total on the card (cost moved to the message)", async () => {
    // Per-turn cost now renders inline in the transcript on real-spend turns;
    // the card carries no accumulating `$` total (system-design §2). Even with
    // a turn that reports a dollar cost, no `agent-cost` cell appears.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: { input_tokens: 100, output_tokens: 20, total_cost_usd: 0.01 },
        spend: { real_spend: true, is_overage: true },
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("agent-cost")).toBeNull();
  });

  it("displays context-utilization bar from the latest agent turn's reconciled occupancy", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    // The Claude bug fixture: caching makes raw `input_tokens` tiny (only the
    // new prompt), while `context_tokens_after_turn` carries the full parent
    // call occupancy. The bar must reflect that value, not marginal input or
    // aggregate billing output.
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 5_000,
          output_tokens: 10_000,
          context_input_tokens: 130_000,
          context_tokens_after_turn: 140_000,
          context_window: 200_000,
        },
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    // (130000 + 10000) / 200000 = 0.70 → "70%" (NOT the ~8% the old
    // input-only formula would have shown from the marginal 5000 input).
    expect(screen.getByTestId("agent-context-bar")).toHaveTextContent("70%");
  });

  it("does not over-report Codex context (cached is already inside input)", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);

    // Codex's adapter sets context_input_tokens to input_tokens alone (its
    // cached count is a subset). The bar must use that reconciled value, not
    // re-add cached on top — which would inflate the percentage.
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 80_000,
          cached_input_tokens: 60_000,
          output_tokens: 20_000,
          context_input_tokens: 80_000,
          context_tokens_after_turn: 100_000,
          context_window: 200_000,
        },
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    // (80000 + 20000) / 200000 = 0.50 → "50%". Re-adding cached would give
    // (80000 + 60000 + 20000) / 200000 = 80%, the regression this guards.
    expect(screen.getByTestId("agent-context-bar")).toHaveTextContent("50%");
  });

  it("hides the context bar when post-turn occupancy is absent", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    // A window without a reconciled occupancy value → occupancy unknown, bar
    // hidden (clean-hide), rather than falling back to a misleading raw input.
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 60_000,
          output_tokens: 10_000,
          context_window: 200_000,
        },
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("agent-context-bar")).toBeNull();
  });

  it("does not fall back to an older percentage when the latest terminal window is absent", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-old",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 90_000,
          output_tokens: 10_000,
          context_input_tokens: 90_000,
          context_tokens_after_turn: 100_000,
          context_window: 200_000,
        },
      },
      {
        role: "agent",
        turn_id: "turn-latest",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:01:00Z",
        ended_at: "2026-05-16T00:01:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 120_000,
          output_tokens: 10_000,
          context_input_tokens: 120_000,
          context_tokens_after_turn: 130_000,
        },
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("agent-context-bar")).toBeNull();
  });

  it("keeps the last completed percentage while a newer turn is streaming", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-complete",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 90_000,
          output_tokens: 10_000,
          context_input_tokens: 90_000,
          context_tokens_after_turn: 100_000,
          context_window: 200_000,
        },
      },
      {
        role: "agent",
        turn_id: "turn-streaming",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:01:00Z",
        status: "streaming",
        items: [],
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("agent-context-bar")).toHaveTextContent("50%");
  });

  it("uses parent-call occupancy instead of aggregate billing output", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-latest",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:01:00Z",
        ended_at: "2026-05-16T00:01:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 600_000,
          output_tokens: 300_000,
          context_input_tokens: 140_000,
          context_tokens_after_turn: 150_000,
          context_window: 200_000,
        },
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("agent-context-bar")).toHaveTextContent("75%");
  });

  it("hides an impossible utilization instead of clamping it to 100%", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-old",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 90_000,
          output_tokens: 10_000,
          context_input_tokens: 90_000,
          context_tokens_after_turn: 100_000,
          context_window: 200_000,
        },
      },
      {
        role: "agent",
        turn_id: "turn-latest",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:01:00Z",
        ended_at: "2026-05-16T00:01:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 2,
          output_tokens: 2_223,
          context_input_tokens: 594_747,
          context_tokens_after_turn: 596_970,
          context_window: 200_000,
        },
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("agent-context-bar")).toBeNull();
  });

  it("renders the environment inventory without replacing selected model intent", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const runtime = state.runtimes[CLAUDE_AGENT.id];
    if (runtime === undefined) throw new Error("unreachable");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...runtime,
      meta: {
        model: "claude-sonnet-4-6",
        harness_version: "2.1.140",
        inventory: {
          tools: ["Bash", "Read"],
          mcp_servers: [{ name: "tiddly", status: "connected" }],
          skills: [{ name: "debug" }],
        },
      },
    };

    await expandCard(CLAUDE_AGENT.id);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("agent-selection-default")).toHaveTextContent(
      "Harness/session default",
    );
    expect(screen.queryByTestId("agent-observed-model")).toBeNull();
    expect(screen.getByTestId("agent-env-trigger-summary")).toHaveTextContent("View details");
  });

  // --- Environment row wiring ------------------------------------------------
  //
  // The row's own behavior — the summary trigger, the status dots, the
  // count-line expansions — is covered in `AgentEnvironment.test.ts`. These
  // pin the wiring: which runtime fields the card feeds it, and that it
  // clean-hides for an agent with nothing to show.

  it("hides the environment row for an agent that reported no inventory", async () => {
    // A fresh agent that has never run: nothing loaded, so no row at all
    // rather than a disclosure that opens onto nothing.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("agent-meta")).toBeNull();
  });

  it("feeds the environment row the rehydrated snapshot time", async () => {
    // Claude's inventory is stream-only, so after a restart the card shows
    // what the last turn loaded and says so.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const runtime = state.runtimes[CLAUDE_AGENT.id];
    if (runtime === undefined) throw new Error("unreachable");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...runtime,
      meta: {
        model: "claude-fable-5-1",
        harness_version: "2.1.274",
        inventory: { agents: ["Explore"] },
      },
      meta_as_of: "2026-09-17T12:00:00Z",
    };

    await expandCard(CLAUDE_AGENT.id);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await fireEvent.click(screen.getByTestId("agent-env-toggle"));

    expect(screen.getByTestId("agent-env-as-of")).toHaveTextContent(/^as of /);
  });

  it("renders a Codex card's rollout inventory with no status dot", async () => {
    // Codex records no MCP status anywhere, so its servers come from
    // `config.toml` — a configured name is not a runtime status and must not
    // render as one.
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    const runtime = state.runtimes[CODEX_AGENT.id];
    if (runtime === undefined) throw new Error("unreachable");
    state.runtimes[CODEX_AGENT.id] = {
      ...runtime,
      meta: {
        model: "gpt-5.6-terra",
        harness_version: "0.154.0",
        inventory: {
          mcp_servers: [{ name: "tiddly", status: "configured" }],
          skills: [{ name: "build-report", description: "Build reports." }],
          approved_commands: ["ls"],
          settings: [{ label: "Sandbox", value: "read-only" }],
        },
      },
    };

    await expandCard(CODEX_AGENT.id);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });
    await fireEvent.click(screen.getByTestId("agent-env-toggle"));

    expect(screen.getByTestId("agent-env-mcp")).toHaveTextContent("tiddly");
    expect(screen.queryByTestId("agent-env-mcp-dot")).toBeNull();
    expect(screen.getByTestId("agent-env-list-approved_commands")).toBeInTheDocument();
    const settings = screen.getByTestId("agent-env-settings");
    expect(within(settings).getByText("Sandbox")).toBeInTheDocument();
    expect(within(settings).getByText("read-only")).toBeInTheDocument();
  });

  // --- Model / effort: change actions + intent display -----------------------

  it("Claude exposes one model settings action", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await openAgentActions();
    await waitFor(() => expect(screen.getByTestId("agent-selection-settings")).toBeInTheDocument());
    expect(screen.getByTestId("agent-selection-settings")).toHaveTextContent("Model settings");
  });

  it("Antigravity exposes the selection action like every other harness", async () => {
    // It had none while its model was harness-owned global config; `agy` 1.1.x
    // made both axes per-invocation, so the action is no longer withheld.
    const state = await loadState();
    await state.registerAgent(ANTIGRAVITY_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [ANTIGRAVITY_AGENT] } });

    await openAgentActions();
    expect(screen.queryByTestId("agent-selection-settings")).not.toBeNull();
  });

  it("model settings saves only the settings the user changed", async () => {
    const state = await loadState();
    const agent = {
      ...CLAUDE_AGENT,
      model: "opus",
      effort: "high",
      model_choices: ["opus"],
      effort_choices: ["high"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await openAgentActions();
    await waitFor(() => expect(screen.getByTestId("agent-selection-settings")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("agent-selection-settings"));

    await screen.findByTestId("change-selection-model");
    await fireEvent.click(screen.getByTestId("change-selection-model-choice-sonnet"));
    await fireEvent.click(screen.getByTestId("change-selection-model-choice-opus"));
    await fireEvent.click(screen.getByTestId("change-save"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, {
      model: "sonnet",
      model_choices: ["sonnet"],
    });
  });

  it("Model settings preserves an untouched unpinned agent", async () => {
    const state = await loadState();
    const agent = { ...CLAUDE_AGENT, model: null, effort: null };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await openAgentActions();
    await waitFor(() => expect(screen.getByTestId("agent-selection-settings")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("agent-selection-settings"));

    await screen.findByTestId("change-selection-model");
    expect(screen.queryByTestId("change-selection-model-current")).toBeNull();
    expect(screen.queryByTestId("change-selection-effort-current")).toBeNull();
    await fireEvent.click(screen.getByTestId("change-save"));

    // Nothing changed, so nothing is sent that could pin a value.
    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, {});
  });

  it("requires a compatible effort before saving a newly configured attached Antigravity agent", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...ANTIGRAVITY_AGENT,
      model: null,
      effort: null,
      model_choices: [],
      effort_choices: [],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-selection-settings"));
    await fireEvent.click(screen.getByTestId("change-selection-model-choice-three-level-model"));

    expect(screen.getByTestId("change-selection-invalid")).toHaveTextContent(
      "Choose a reasoning effort supported by the current model before saving.",
    );
    expect(screen.getByTestId("change-save")).toBeDisabled();
    expect(screen.getByTestId("change-cancel")).toBeEnabled();

    await fireEvent.click(screen.getByTestId("change-selection-effort-choice-high"));
    expect(screen.getByTestId("change-save")).toBeEnabled();
  });

  it("changing only effort leaves an unpinned model unset", async () => {
    const state = await loadState();
    const agent = { ...CLAUDE_AGENT, model: null, effort: null };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await openAgentActions();
    await waitFor(() => expect(screen.getByTestId("agent-selection-settings")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("agent-selection-settings"));
    await fireEvent.click(screen.getByTestId("change-selection-effort-choice-medium"));
    await fireEvent.click(screen.getByTestId("change-save"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, {
      effort: "medium",
      effort_choices: ["medium"],
    });
  });

  it("Change model includes an unknown persisted value so Save preserves it", async () => {
    const state = await loadState();
    const agent = { ...CLAUDE_AGENT, model: "future-opus", model_choices: ["future-opus"] };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await openAgentActions();
    await waitFor(() => expect(screen.getByTestId("agent-selection-settings")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("agent-selection-settings"));

    expect(await screen.findByTestId("change-selection-model-choice-future-opus")).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(screen.queryByTestId("change-selection-model-implicit")).toBeNull();
    await fireEvent.click(screen.getByTestId("change-save"));

    // Untouched, so the unknown value is not sent back at all: the backend
    // keeps it.
    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, {});
  });

  it("Change model uses the segmented toggle for an in-catalog model", async () => {
    const state = await loadState();
    const agent = { ...CLAUDE_AGENT, model: "opus", model_choices: ["opus"] };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await openAgentActions();
    await waitFor(() => expect(screen.getByTestId("agent-selection-settings")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("agent-selection-settings"));

    expect(await screen.findByTestId("change-selection-model-choice-opus")).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  });

  it("keeps the change dialog open and non-dismissible while saving", async () => {
    const state = await loadState();
    const agent = { ...CLAUDE_AGENT, model: "opus", model_choices: ["opus"] };
    await state.registerAgent(agent);
    const pending = deferred();
    setAgentSelectionMock.mockReturnValueOnce(pending.promise);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await openAgentActions();
    await waitFor(() => expect(screen.getByTestId("agent-selection-settings")).toBeInTheDocument());
    await fireEvent.click(screen.getByTestId("agent-selection-settings"));
    await fireEvent.click(screen.getByTestId("change-save"));

    expect(screen.getByTestId("change-selection-panel")).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByTestId("dialog-close")).toBeNull());

    pending.resolve(undefined);
    await waitFor(() => expect(screen.queryByTestId("change-selection-panel")).toBeNull());
  });

  it("configures independent additional choices in the shared settings dialog", async () => {
    const state = await loadState();
    const agent = {
      ...CLAUDE_AGENT,
      model: "opus",
      effort: "high",
      model_choices: ["opus"],
      effort_choices: ["high"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-selection-settings"));
    await fireEvent.click(screen.getByTestId("change-selection-model-choice-sonnet"));
    await fireEvent.click(screen.getByTestId("change-selection-effort-choice-medium"));
    await fireEvent.click(screen.getByTestId("change-save"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, {
      model_choices: ["opus", "sonnet"],
      effort_choices: ["high", "medium"],
    });
  });

  it("saves quick choices without changing a legacy unsupported effort", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...CODEX_AGENT,
      model: "gpt-6-luna",
      effort: "ultra",
      model_choices: ["gpt-6-luna"],
      effort_choices: ["ultra"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-selection-settings"));
    await fireEvent.click(await screen.findByTestId("change-selection-effort-choice-max"));
    expect(screen.queryByTestId("change-selection-invalid")).toBeNull();
    const save = screen.getByTestId("change-save");
    expect(save).toBeEnabled();
    await fireEvent.click(save);
    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, {
      effort_choices: ["ultra", "max"],
    });
  });

  it("quick-switches model and effort independently when each has two choices", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...CLAUDE_AGENT,
      model: "opus",
      effort: "high",
      model_choices: ["opus", "sonnet"],
      effort_choices: ["high", "medium"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const modelChip = screen.getByTestId("agent-model-chip");
    expect(modelChip).toHaveAccessibleName(/Current model: Opus.*Switch to Sonnet/);
    await fireEvent.click(modelChip);

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, { model: "sonnet" });
  });

  it("a settings save sends only the model the user changed, so another client's effort change survives", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...CLAUDE_AGENT,
      model: "opus",
      effort: "high",
      model_choices: ["opus"],
      effort_choices: ["high"],
    };
    await state.registerAgent(agent);
    const { rerender } = render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-selection-settings"));
    await screen.findByTestId("change-selection-model");
    // An orchestrator changes the effort while the editor is open.
    await rerender({
      projectId: PROJECT_ID,
      agents: [{ ...agent, effort: "medium", effort_choices: ["high", "medium"] }],
    });
    await fireEvent.click(screen.getByTestId("change-selection-model-choice-sonnet"));
    await fireEvent.click(screen.getByTestId("change-selection-model-choice-opus"));
    await fireEvent.click(screen.getByTestId("change-save"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, {
      model: "sonnet",
      model_choices: ["sonnet"],
    });
  });

  it("opens a direct menu for three model choices", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...CLAUDE_AGENT,
      model: "opus",
      effort: "high",
      model_choices: ["opus", "sonnet", "haiku"],
      effort_choices: ["high"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await fireEvent.click(screen.getByTestId("agent-model-chip"));
    const menu = await screen.findByTestId("agent-model-menu");
    expect(menu).toHaveClass("min-w-28", "p-0.5", "text-xs");
    expect(await screen.findByTestId("agent-model-option-sonnet")).toHaveClass(
      "px-2",
      "py-1",
      "leading-4",
    );
    expect(screen.queryByTestId("agent-model-option-opus")).toBeNull();
    expect(screen.getByTestId("agent-model-option-sonnet")).toHaveTextContent("Sonnet");
    await fireEvent.click(await screen.findByTestId("agent-model-option-haiku"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, { model: "haiku" });
  });

  it("opens a direct menu for three effort choices without changing the model", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...CLAUDE_AGENT,
      model: "opus",
      effort: "high",
      model_choices: ["opus"],
      effort_choices: ["high", "medium", "low"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await fireEvent.click(screen.getByTestId("agent-effort-chip"));
    await fireEvent.click(await screen.findByTestId("agent-effort-option-low"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, { effort: "low" });
  });

  it("announces and atomically applies an Antigravity model switch that adjusts effort", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...ANTIGRAVITY_AGENT,
      model: "three-level-model",
      effort: "high",
      model_choices: ["three-level-model", "medium-only-model"],
      effort_choices: ["high", "medium"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const modelChip = screen.getByTestId("agent-model-chip");
    expect(modelChip).toHaveAccessibleName(/Switch to Medium Only Model — effort becomes Medium/);
    await fireEvent.click(modelChip);

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, {
      model: "medium-only-model",
      effort: "medium",
    });
  });

  // Real ids on purpose: this pins Carbon's table entry, which lacks the
  // `xhigh` that Neon and Hydrogen take, against the switch rule.
  it("moves a Neon agent at XHigh to Carbon at High, the nearest level Carbon takes", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...ANTIGRAVITY_AGENT,
      model: "gemini-4-neon",
      effort: "xhigh",
      model_choices: ["gemini-4-neon", "gemini-4-carbon"],
      effort_choices: ["low", "medium", "high", "xhigh"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const modelChip = screen.getByTestId("agent-model-chip");
    expect(modelChip).toHaveAccessibleName(/Switch to Gemini 4 Carbon — effort becomes High/);
    await fireEvent.click(modelChip);

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, {
      model: "gemini-4-carbon",
      effort: "high",
    });
  });

  // The built-in quick choices offer no `high`, so Carbon lands on `medium` and
  // its only other effort choice, `xhigh`, is one Carbon refuses.
  it("moves a new Antigravity agent to Carbon at Medium and disables its XHigh switch", async () => {
    const state = await loadState();
    const defaults = DEFAULT_AGENT_SELECTIONS.antigravity;
    const onNeon: AgentRecord = {
      ...ANTIGRAVITY_AGENT,
      model: defaults.default_model,
      effort: defaults.default_effort,
      model_choices: [...defaults.model_choices],
      effort_choices: [...defaults.effort_choices],
    };
    await state.registerAgent(onNeon);
    const view = render(Sidebar, { props: { projectId: PROJECT_ID, agents: [onNeon] } });

    const modelChip = screen.getByTestId("agent-model-chip");
    expect(modelChip).toHaveAccessibleName(/Switch to Gemini 4 Carbon — effort becomes Medium/);
    await fireEvent.click(modelChip);
    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(onNeon.id, {
      model: "gemini-4-carbon",
      effort: "medium",
    });

    const onCarbon: AgentRecord = { ...onNeon, model: "gemini-4-carbon", effort: "medium" };
    await state.registerAgent(onCarbon);
    await view.rerender({ projectId: PROJECT_ID, agents: [onCarbon] });
    const effortChip = screen.getByTestId("agent-effort-chip");
    expect(effortChip).toHaveTextContent("Medium");
    expect(effortChip).toBeDisabled();
  });

  it("names an agent's left-out Antigravity model and disables levels it lacks", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...ANTIGRAVITY_AGENT,
      model: "left-out-model",
      effort: "medium",
      model_choices: ["left-out-model"],
      effort_choices: ["medium", "high", "xhigh"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    expect(screen.getByTestId("agent-model-chip")).toHaveTextContent("Left Out Model");
    await fireEvent.click(screen.getByTestId("agent-effort-chip"));
    expect(await screen.findByTestId("agent-effort-option-xhigh")).toHaveAttribute(
      "aria-disabled",
      "true",
    );
    expect(screen.getByTestId("agent-effort-option-high")).not.toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });

  // `gemini-3.7-flash` is deliberately NOT updated: it is a real model the
  // table no longer lists, as an agent created before its removal still
  // carries, so this pins that the sidebar keeps working for such an agent.
  // (Google has since retired it from `agy` too, so its turns now fail.)
  it("preserves effort when switching to an unknown Antigravity model", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...ANTIGRAVITY_AGENT,
      model: "gemini-3.7-flash",
      effort: "medium",
      model_choices: ["gemini-3.7-flash", "future-model"],
      effort_choices: ["medium"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await fireEvent.click(screen.getByTestId("agent-model-chip"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, {
      model: "future-model",
    });
  });

  it("hides effort only for an explicitly known no-effort Antigravity model", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...ANTIGRAVITY_AGENT,
      model: "no-effort-model",
      effort: null,
      model_choices: ["no-effort-model"],
      effort_choices: ["high"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    expect(screen.getByTestId("agent-model-chip")).toBeInTheDocument();
    expect(screen.queryByTestId("agent-effort-chip")).toBeNull();
  });

  it("disables an Antigravity model target with no compatible configured effort", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...ANTIGRAVITY_AGENT,
      model: "three-level-model",
      effort: "high",
      model_choices: ["three-level-model", "medium-only-model"],
      effort_choices: ["high"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const modelChip = screen.getByTestId("agent-model-chip");
    expect(modelChip).toBeDisabled();
    expect(modelChip).not.toHaveAttribute("title");
    expect(modelChip).toHaveAttribute("data-tooltip-trigger");
  });

  it("blocks both quick controls while a complete selection write is pending", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...CLAUDE_AGENT,
      model: "opus",
      effort: "high",
      model_choices: ["opus", "sonnet"],
      effort_choices: ["high", "medium", "low"],
    };
    await state.registerAgent(agent);
    const pending = deferred();
    setAgentSelectionMock.mockReturnValueOnce(pending.promise);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    await fireEvent.click(screen.getByTestId("agent-model-chip"));
    expect(screen.getByTestId("agent-model-chip")).toHaveClass("cursor-default");
    expect(screen.getByTestId("agent-model-chip")).not.toHaveClass("cursor-not-allowed");
    expect(screen.getByTestId("agent-effort-chip")).toBeDisabled();
    await fireEvent.click(screen.getByTestId("agent-effort-chip"));
    expect(setAgentSelectionMock).toHaveBeenCalledTimes(1);
    pending.resolve(undefined);
    await waitFor(() => expect(screen.getByTestId("agent-effort-chip")).toBeEnabled());
  });

  it("tracks concurrent selection saves and failures independently per agent", async () => {
    const state = await loadState();
    const claude: AgentRecord = {
      ...CLAUDE_AGENT,
      model: "opus",
      effort: "high",
      model_choices: ["opus", "sonnet"],
      effort_choices: ["high", "medium"],
    };
    const codex: AgentRecord = {
      ...CODEX_AGENT,
      model: "gpt-5.6-sol",
      effort: "high",
      model_choices: ["gpt-5.6-sol", "gpt-5.6-terra"],
      effort_choices: ["high", "medium"],
    };
    await state.registerAgent(claude);
    await state.registerAgent(codex);
    const claudeSave = deferred();
    const codexSave = deferred();
    setAgentSelectionMock.mockImplementation((id) =>
      id === claude.id ? claudeSave.promise : codexSave.promise,
    );
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [claude, codex] } });
    const cards = screen.getAllByTestId("sidebar-agent");
    // A saved model the picker no longer lists is labelled by its raw id.
    expect(within(cards[1]!).getByTestId("agent-model-chip")).toHaveTextContent("gpt-5.6-sol");

    await fireEvent.click(within(cards[0]!).getByTestId("agent-model-chip"));
    await fireEvent.click(within(cards[1]!).getByTestId("agent-model-chip"));
    expect(within(cards[0]!).getByTestId("agent-effort-chip")).toBeDisabled();
    expect(within(cards[1]!).getByTestId("agent-effort-chip")).toBeDisabled();

    claudeSave.reject(new Error("claude registry failed"));
    await waitFor(() =>
      expect(within(cards[0]!).getByTestId("agent-selection-save-error")).toHaveTextContent(
        "claude registry failed",
      ),
    );
    expect(within(cards[0]!).getByTestId("agent-effort-chip")).toBeEnabled();
    expect(within(cards[1]!).getByTestId("agent-effort-chip")).toBeDisabled();

    codexSave.resolve(undefined);
    await waitFor(() => expect(within(cards[1]!).getByTestId("agent-effort-chip")).toBeEnabled());
    expect(within(cards[0]!).getByTestId("agent-selection-save-error")).toBeInTheDocument();
  });

  it("disables a two-choice effort target that the current Antigravity model rejects", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...ANTIGRAVITY_AGENT,
      model: "medium-only-model",
      effort: "medium",
      model_choices: ["medium-only-model"],
      effort_choices: ["medium", "high"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const effortChip = screen.getByTestId("agent-effort-chip");
    expect(effortChip).toBeDisabled();
    expect(effortChip).not.toHaveAttribute("title");
    expect(effortChip).toHaveAttribute("data-tooltip-trigger");
  });

  it.each([[["ultra", "max"]], [["max", "ultra"]]])(
    "selects the eligible effort from %j when MCP has cleared the effort",
    async (effortChoices) => {
      const state = await loadState();
      const agent: AgentRecord = {
        ...CODEX_AGENT,
        model: "gpt-6-luna",
        effort: null,
        model_choices: ["gpt-6-luna"],
        effort_choices: effortChoices,
      };
      await state.registerAgent(agent);
      render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

      const chip = screen.getByTestId("agent-effort-chip");
      expect(chip).toBeEnabled();
      expect(chip).toHaveAccessibleName(/Harness default.*Switch to Max/);
      await fireEvent.click(chip);
      expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, { effort: "max" });
    },
  );

  it("a sole choice can be adopted when the current value is null", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...CLAUDE_AGENT,
      model: null,
      effort: null,
      model_choices: ["sonnet"],
      effort_choices: ["medium"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const modelChip = screen.getByTestId("agent-model-chip");
    expect(modelChip).toHaveAccessibleName(/Current model: Harness default.*Switch to Sonnet/);
    await fireEvent.click(modelChip);

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(agent.id, { model: "sonnet" });
  });

  it("keeps the quick switch usable and surfaces a persistence failure", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...CLAUDE_AGENT,
      model: "opus",
      effort: "high",
      model_choices: ["opus", "sonnet"],
      effort_choices: ["high", "medium"],
    };
    await state.registerAgent(agent);
    setAgentSelectionMock.mockRejectedValueOnce(new Error("registry is read-only"));
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const toggle = screen.getByTestId("agent-model-chip");
    await fireEvent.click(toggle);

    await waitFor(() =>
      expect(screen.getByTestId("agent-selection-save-error")).toHaveTextContent(
        "registry is read-only",
      ),
    );
    expect(toggle).toBeEnabled();
  });

  it("sidebar shows the SELECTED model even when the observed model differs (post-turn state)", async () => {
    const state = await loadState();
    const agent = { ...CLAUDE_AGENT, model: "opus", model_choices: ["opus"] };
    await state.registerAgent(agent);
    const runtime = state.runtimes[agent.id];
    if (runtime === undefined) throw new Error("unreachable");
    // A turn has run, so the harness reported a (resolved) observed model that
    // differs from the durable-alias selection.
    state.runtimes[agent.id] = {
      ...runtime,
      meta: {
        model: "claude-opus-4-8",
        harness_version: "2.1.140",
        inventory: {},
      },
    };

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const modelChip = screen.getByTestId("agent-model-chip");
    expect(modelChip).toHaveTextContent("Opus");
    expect(modelChip.tagName).toBe("SPAN");
    expect(modelChip).toHaveClass("cursor-default");
    expect(modelChip).not.toHaveAttribute("title");
    expect(modelChip).toHaveAttribute("data-tooltip-trigger");
    // The selection wins — the observed line is not shown when intent exists.
    expect(screen.queryByTestId("agent-observed-model")).toBeNull();
  });

  it("sidebar does not turn an observed model into future-send intent when unpinned", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT); // no selected model
    const runtime = state.runtimes[CLAUDE_AGENT.id];
    if (runtime === undefined) throw new Error("unreachable");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...runtime,
      meta: {
        model: "claude-sonnet-4-6",
        harness_version: "2.1.140",
        inventory: {},
      },
    };

    render(Sidebar, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] },
    });
    expect(screen.getByTestId("agent-selection-default")).toHaveTextContent(
      "Harness/session default",
    );
    expect(screen.queryByTestId("agent-observed-model")).toBeNull();
  });

  it("shows the harness default for an unset model beside an explicit effort", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...CLAUDE_AGENT,
      effort: "medium",
      effort_choices: ["medium"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    expect(screen.getByTestId("agent-model-default")).toHaveTextContent(
      "Model: Harness/session default",
    );
    expect(screen.getByTestId("agent-effort-chip")).toHaveTextContent("Medium");
  });

  it("sidebar shows the selected effort", async () => {
    const state = await loadState();
    const agent = {
      ...CLAUDE_AGENT,
      model: "opus",
      effort: "high",
      model_choices: ["opus"],
      effort_choices: ["high"],
    };
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    expect(screen.getByTestId("agent-effort-chip")).toHaveTextContent("High");
    expect(screen.getByTestId("agent-effort-chip").tagName).toBe("SPAN");
    expect(screen.getByTestId("agent-effort-chip")).toHaveClass("rounded-full");
  });

  it("reserves stable action slots for shared-prefix names", async () => {
    const state = await loadState();
    const a = {
      ...CLAUDE_AGENT,
      id: "00000000-0000-7000-8000-000000000aa1",
      name: "gpt-5-5-minimal",
    };
    const b = {
      ...CLAUDE_AGENT,
      id: "00000000-0000-7000-8000-000000000aa2",
      name: "gpt-5-5-minimal-2",
    };
    await state.registerAgent(a);
    await state.registerAgent(b);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [a, b] } });

    const names = screen.getAllByTestId("agent-name").map((el) => el.textContent?.trim());
    expect(names).toEqual(["gpt-5-5-minimal", "gpt-5-5-minimal-2"]);
    // Hidden controls take no width, so shared-prefix names get the whole
    // column to differ in. `tests/browser/sidebar-reorder.browser.test.ts`
    // measures the geometry; this only pins the class contract jsdom can see.
    for (const toggle of screen.getAllByTestId("agent-visibility-toggle")) {
      expect(toggle).toHaveClass("w-0");
      expect(toggle).toHaveClass("group-hover:w-[26px]");
    }
    for (const trigger of screen.getAllByTestId("agent-actions-trigger")) {
      expect(trigger).toHaveClass("w-0");
      expect(trigger).toHaveClass("group-hover:w-[26px]");
    }
  });
});

/// Clean-hide convention (G10): a metadata cell a harness can't report must
/// render *nothing* — no empty label, no blank bar, no placeholder. These pin
/// the capable-absence cases so a future "show — / n/a" regression fails here.
describe("Sidebar clean-hide for absent metadata", () => {
  it("Codex agent renders no cost cell (subscription model — no dollar figure)", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    // A completed Codex turn with usage but total_cost_usd null.
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: { input_tokens: 100, output_tokens: 20, total_cost_usd: null },
      },
    ];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });
    expect(screen.queryByTestId("agent-cost")).toBeNull();
  });

  it("agent with no metadata renders no cost / quota / rate-limit / context cells", async () => {
    // A freshly-registered agent (no turns, no rate-limit, no meta) — every
    // value-gated cell must be absent, not blank.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    expect(screen.queryByTestId("agent-cost")).toBeNull();
    expect(screen.queryByTestId("agent-context-bar")).toBeNull();
    expect(screen.queryByTestId("agent-meta")).toBeNull();
  });
});

describe("Sidebar transcript diagnostics", () => {
  it("never renders an aggregate transcript-warning indicator", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });

    expect(screen.queryByTestId("agent-parse-warnings")).not.toBeInTheDocument();
  });
});

// agent-scoped events not crashing the component — direct-listener
// integration covered by index.test.ts already.
describe("Sidebar agent-scoped event tolerance", () => {
  it("keeps the next Antigravity selection when a reply reports another model", async () => {
    const state = await loadState();
    const agent: AgentRecord = {
      ...ANTIGRAVITY_AGENT,
      model: "gemini-4-carbon",
      effort: "low",
      model_choices: ["gemini-4-carbon"],
      effort_choices: ["low"],
    };
    await state.registerAgent(agent);
    await expandCard(agent.id);
    const runtime = state.runtimes[agent.id];
    if (runtime === undefined) throw new Error("expected agent runtime");
    state.runtimes[agent.id] = {
      ...runtime,
      meta: { model: "gemini-4-neon", harness_version: "1.5.24", inventory: {} },
    };

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });
    expect(screen.getByTestId("agent-model-chip")).toHaveTextContent(/^Gemini 4 Carbon$/);
    expect(screen.getByTestId("agent-effort-chip")).toHaveTextContent(/^Low$/);
  });

  it("does not crash on session_meta / rate_limit_event", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    // The state-module listener is mocked-but-existing; fire events
    // through it by calling the captured callback. Sidebar should
    // re-render with the new runtime values, not crash.
    const meta: NormalizedEvent = {
      type: "session_meta",
      agent_id: CLAUDE_AGENT.id,
      model: "claude-sonnet-4-6",
      harness_version: "2.1.140",
      inventory: {},
      raw: {},
    };
    const runtime = state.runtimes[CLAUDE_AGENT.id];
    if (runtime === undefined) throw new Error("unreachable");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...runtime,
      meta: {
        model: meta.model,
        harness_version: meta.harness_version,
        inventory: meta.inventory,
      },
    };
    // Runtime metadata never becomes future-send intent.
    await waitFor(() => {
      expect(screen.getByTestId("agent-selection-default")).toHaveTextContent(
        "Harness/session default",
      );
      expect(screen.queryByTestId("agent-observed-model")).toBeNull();
    });
  });
});

/// Inline rename editor. The card's name swaps to an <input> with live
/// validation; Enter / the save icon commit, Escape / blur cancel (never
/// persist on blur). Entry points are the "Rename" action in the ⋯ menu and a
/// name-only double-click. Commits route through the mocked workspace
/// `renameAgent`; the backend stays authoritative, the frontend check is UX.
describe("Sidebar inline rename", () => {
  async function enterEditViaMenu(agent: AgentRecord): Promise<HTMLInputElement> {
    const state = await loadState();
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });
    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-action-rename"));
    return (await screen.findByTestId("agent-rename-input")) as HTMLInputElement;
  }

  it("the Rename action enters edit mode seeded with the current name", async () => {
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    expect(input).toHaveValue("alice");
    // The name span is gone while editing.
    expect(screen.queryByTestId("agent-name")).toBeNull();
  });

  it("double-clicking the name text enters rename without changing collapse state", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await expandCard(CLAUDE_AGENT.id);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const name = screen.getByTestId("agent-name");
    expect(name).not.toHaveAttribute("title");
    await fireEvent.click(name);
    expect(screen.getByTestId("sidebar-agent")).toHaveAttribute("data-collapsed", "false");
    await fireEvent.dblClick(name);
    expect(await screen.findByTestId("agent-rename-input")).toBeInTheDocument();
    await fireEvent.keyDown(screen.getByTestId("agent-rename-input"), { key: "Escape" });
    expect(screen.getByTestId("sidebar-agent")).toHaveAttribute("data-collapsed", "false");
  });

  it("the input is not nested inside the collapse toggle (no nested interactive)", async () => {
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    expect(input.closest("button")).toBeNull();
  });

  it("Enter commits the new name via renameAgent and exits edit mode", async () => {
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    await fireEvent.input(input, { target: { value: "alice2" } });
    await fireEvent.keyDown(input, { key: "Enter" });

    expect(renameAgentMock).toHaveBeenCalledWith(CLAUDE_AGENT.id, "alice2");
    await waitFor(() => expect(screen.queryByTestId("agent-rename-input")).toBeNull());
  });

  it("the save icon commits the new name via renameAgent", async () => {
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    await fireEvent.input(input, { target: { value: "alice2" } });

    const save = screen.getByTestId("agent-rename-save");
    // mousedown-preventDefault keeps focus so the click commits before any
    // blur-cancel; the click does the actual commit.
    await fireEvent.mouseDown(save);
    await fireEvent.click(save);

    expect(renameAgentMock).toHaveBeenCalledWith(CLAUDE_AGENT.id, "alice2");
    await waitFor(() => expect(screen.queryByTestId("agent-rename-input")).toBeNull());
  });

  it("trims the draft before submitting (validated value equals submitted value)", async () => {
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    await fireEvent.input(input, { target: { value: "  alice2  " } });
    await fireEvent.keyDown(input, { key: "Enter" });
    expect(renameAgentMock).toHaveBeenCalledWith(CLAUDE_AGENT.id, "alice2");
  });

  it("Escape reverts without calling renameAgent", async () => {
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    await fireEvent.input(input, { target: { value: "alice2" } });
    await fireEvent.keyDown(input, { key: "Escape" });

    expect(renameAgentMock).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByTestId("agent-rename-input")).toBeNull());
    expect(screen.getByTestId("agent-name")).toHaveTextContent("alice");
  });

  it("blur (click-away) reverts without calling renameAgent — never persists on blur", async () => {
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    await fireEvent.input(input, { target: { value: "alice2" } });
    await fireEvent.blur(input);

    expect(renameAgentMock).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByTestId("agent-rename-input")).toBeNull());
    expect(screen.getByTestId("agent-name")).toHaveTextContent("alice");
  });

  it("renaming to the agent's own name (case variant) is allowed — exclude-self", async () => {
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    // "Alice" canonicalizes to "alice" (the agent's own); exclude-self means it
    // is not a duplicate, and it differs verbatim, so it commits.
    await fireEvent.input(input, { target: { value: "Alice" } });
    expect(screen.getByTestId("agent-rename-save")).not.toBeDisabled();
    await fireEvent.keyDown(input, { key: "Enter" });
    expect(renameAgentMock).toHaveBeenCalledWith(CLAUDE_AGENT.id, "Alice");
  });

  it("an unchanged name skips the backend round-trip and just exits", async () => {
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    await fireEvent.keyDown(input, { key: "Enter" });
    expect(renameAgentMock).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByTestId("agent-rename-input")).toBeNull());
  });

  it("a duplicate of another agent disables save and blocks commit", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });

    await openAgentActions(0);
    await fireEvent.click(await screen.findByTestId("agent-action-rename"));
    const input = (await screen.findByTestId("agent-rename-input")) as HTMLInputElement;

    await fireEvent.input(input, { target: { value: "bob" } });
    const save = screen.getByTestId("agent-rename-save");
    expect(save).toBeDisabled();
    // The live message rides the input's title tooltip in the cramped card.
    expect(input).not.toHaveAttribute("title");
    expect(input).toHaveAttribute("aria-invalid", "true");

    // Enter is a no-op while invalid; the agent stays in edit mode.
    await fireEvent.keyDown(input, { key: "Enter" });
    expect(renameAgentMock).not.toHaveBeenCalled();
    expect(screen.getByTestId("agent-rename-input")).toBeInTheDocument();
  });

  it("an emptied field disables save without showing a nag message", async () => {
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    await fireEvent.input(input, { target: { value: "" } });
    expect(screen.getByTestId("agent-rename-save")).toBeDisabled();
    // `empty` is suppressed — no scary message mid-edit (aria-invalid still set).
    expect(input).not.toHaveAttribute("title");
    expect(input).toHaveAttribute("aria-invalid", "true");
  });

  it("double-Enter while a rename is in flight commits only once", async () => {
    // Defer the resolution so the second Enter lands mid-flight (renaming=true),
    // exercising the re-entry guard the save button already enforces.
    let resolve: (() => void) | undefined;
    renameAgentMock.mockImplementationOnce(
      () =>
        new Promise<void>((r) => {
          resolve = () => r();
        }),
    );

    const input = await enterEditViaMenu(CLAUDE_AGENT);
    await fireEvent.input(input, { target: { value: "alice2" } });
    await fireEvent.keyDown(input, { key: "Enter" });
    await fireEvent.keyDown(input, { key: "Enter" });

    expect(renameAgentMock).toHaveBeenCalledTimes(1);
    resolve?.();
    await waitFor(() => expect(screen.queryByTestId("agent-rename-input")).toBeNull());
  });

  it("a backend rejection keeps edit mode and surfaces the error", async () => {
    renameAgentMock.mockRejectedValueOnce(new Error("registry locked"));
    const input = await enterEditViaMenu(CLAUDE_AGENT);
    await fireEvent.input(input, { target: { value: "alice2" } });
    await fireEvent.keyDown(input, { key: "Enter" });

    const err = await screen.findByTestId("agent-rename-error");
    expect(err).toHaveTextContent("registry locked");
    // Still editing — the agent is kept on the field for a retry.
    expect(screen.getByTestId("agent-rename-input")).toBeInTheDocument();
  });
});

describe("Sidebar pane visibility + assignment", () => {
  async function importPanes() {
    return await import("$lib/state/transcriptPanes.svelte");
  }

  it("eye toggle hides and shows an agent within its pane", async () => {
    const panes = await importPanes();
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });

    const toggles = screen.getAllByTestId("agent-visibility-toggle");
    await fireEvent.click(toggles[0]!);
    expect(
      panes.isAgentHidden(PROJECT_ID, [CLAUDE_AGENT.id, CODEX_AGENT.id], CLAUDE_AGENT.id),
    ).toBe(true);
    await fireEvent.click(toggles[0]!);
    expect(
      panes.isAgentHidden(PROJECT_ID, [CLAUDE_AGENT.id, CODEX_AGENT.id], CLAUDE_AGENT.id),
    ).toBe(false);
  });

  it("alt-click solos the agent; alt-click again restores", async () => {
    const panes = await importPanes();
    const roster = [CLAUDE_AGENT.id, CODEX_AGENT.id];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });

    const toggles = screen.getAllByTestId("agent-visibility-toggle");
    await fireEvent.click(toggles[0]!, { altKey: true });
    expect(panes.isAgentHidden(PROJECT_ID, roster, CLAUDE_AGENT.id)).toBe(false);
    expect(panes.isAgentHidden(PROJECT_ID, roster, CODEX_AGENT.id)).toBe(true);

    await fireEvent.click(toggles[0]!, { altKey: true });
    expect(panes.hiddenCount(PROJECT_ID, roster)).toBe(0);
  });

  it("shows the hidden count with a Show-all reset only while something is hidden", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });

    expect(screen.queryByTestId("sidebar-show-all-agents")).not.toBeInTheDocument();

    await fireEvent.click(screen.getAllByTestId("agent-visibility-toggle")[1]!);
    const reset = screen.getByTestId("sidebar-show-all-agents");
    expect(reset).toHaveTextContent("1 hidden");

    await fireEvent.click(reset);
    expect(screen.queryByTestId("sidebar-show-all-agents")).not.toBeInTheDocument();
  });

  it("offers Move to new pane for multi-agent projects and moves the agent", async () => {
    const panes = await importPanes();
    const selection = await import("$lib/state/recipientSelection.svelte");
    const roster = [CLAUDE_AGENT.id, CODEX_AGENT.id];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });

    const menu = await openAgentActions(1);
    await fireEvent.click(within(menu).getByTestId("agent-move-to-new-pane"));

    const layout = panes.layoutFor(PROJECT_ID, roster);
    expect(layout.panes).toHaveLength(2);
    expect(layout.panes[1]!.members).toEqual([CODEX_AGENT.id]);
    expect(layout.panes[0]!.members).toEqual([CLAUDE_AGENT.id]);
    // Adding the agent to a pane selects its compose chip.
    expect(selection.selectionFor(PROJECT_ID)).toEqual([CODEX_AGENT.id]);
  });

  it("lists other panes as move targets once split, excluding the agent's own", async () => {
    const panes = await importPanes();
    const selection = await import("$lib/state/recipientSelection.svelte");
    const roster = [CLAUDE_AGENT.id, CODEX_AGENT.id];
    const newPane = panes.moveAgentToNewPane(PROJECT_ID, roster, CODEX_AGENT.id);
    const pane1 = panes.layoutFor(PROJECT_ID, roster).panes[0]!.id;
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });

    // alice (pane 1) can move to pane 2 — but not to her own pane.
    const menu = await openAgentActions(0);
    expect(within(menu).queryByTestId(`agent-move-to-pane-${pane1}`)).not.toBeInTheDocument();
    await fireEvent.click(within(menu).getByTestId(`agent-move-to-pane-${newPane}`));

    expect(panes.layoutFor(PROJECT_ID, roster).panes[1]!.members).toEqual([
      CODEX_AGENT.id,
      CLAUDE_AGENT.id,
    ]);
    // The direct move-to-new-pane in setup is a pure layout op (no selection
    // change); only the menu gesture selects the moved agent's compose chip.
    expect(selection.selectionFor(PROJECT_ID)).toEqual([CLAUDE_AGENT.id]);
  });

  it("hides Move to new pane for a single-agent project", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const menu = await openAgentActions(0);
    expect(within(menu).queryByTestId("agent-move-to-new-pane")).not.toBeInTheDocument();
  });
});

describe("Sidebar — agent reordering", () => {
  // A completed or cancelled drag arms a capture-phase `click` listener on
  // `window` to swallow the synthesized click, and removes it on a `setTimeout(0)`
  // macrotask. A test that ends right after `pointerUp` never lets that macrotask
  // run, so the listener outlives the test and eats the first click of the next
  // one — which manifests as an unrelated menu that mysteriously won't open.
  // Draining one macrotask here lets the guard disarm itself.
  afterEach(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });

  const THREE_AGENTS = [CLAUDE_AGENT, CODEX_AGENT, ANTIGRAVITY_AGENT];

  function grip(index: number): HTMLElement {
    const grips = screen.getAllByTestId("agent-drag-grip");
    const el = grips.at(index);
    if (el === undefined) throw new Error("expected a drag grip");
    return el;
  }

  it("keeps reorder actions out of the agent menu", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: THREE_AGENTS } });
    const menu = await openAgentActions(1);
    expect(within(menu).queryByTestId("agent-move-up")).not.toBeInTheDocument();
    expect(within(menu).queryByTestId("agent-move-down")).not.toBeInTheDocument();
  });

  it("hides the drag grip for a single-agent roster", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    expect(screen.queryAllByTestId("agent-drag-grip")).toHaveLength(0);
  });

  it("a plain drag-grip click does not toggle the card", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: THREE_AGENTS } });
    const card = screen.getAllByTestId("sidebar-agent")[0]!;
    // Whatever the card started as, the grip must leave it there.
    expect(card).toHaveAttribute("data-collapsed", "true");
    await fireEvent.click(grip(0));
    expect(card).toHaveAttribute("data-collapsed", "true");
  });

  it("Alt+ArrowDown with focus inside a card moves that agent down", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: THREE_AGENTS } });
    const names = screen.getAllByTestId("agent-name");
    await fireEvent.keyDown(names[1]!, { key: "ArrowDown", altKey: true });
    expect(reorderAgentsMock).toHaveBeenCalledWith(PROJECT_ID, [
      CLAUDE_AGENT.id,
      ANTIGRAVITY_AGENT.id,
      CODEX_AGENT.id,
    ]);
  });

  it("Alt+ArrowUp at the top is a no-op", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: THREE_AGENTS } });
    const names = screen.getAllByTestId("agent-name");
    await fireEvent.keyDown(names[0]!, { key: "ArrowUp", altKey: true });
    expect(reorderAgentsMock).not.toHaveBeenCalled();
  });

  // macOS WebKit does not focus buttons on click, so the chord must also work
  // scoped to the card under the pointer, with no focus involved.
  it("Alt+ArrowDown moves the hovered card when nothing in it has focus", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: THREE_AGENTS } });
    const cards = screen.getAllByTestId("sidebar-agent");
    await fireEvent.pointerEnter(cards[1]!);
    await fireEvent.keyDown(window, { key: "ArrowDown", altKey: true });
    expect(reorderAgentsMock).toHaveBeenCalledWith(PROJECT_ID, [
      CLAUDE_AGENT.id,
      ANTIGRAVITY_AGENT.id,
      CODEX_AGENT.id,
    ]);
  });

  it("Alt+Arrow does nothing when no card is hovered or focused", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: THREE_AGENTS } });
    const cards = screen.getAllByTestId("sidebar-agent");
    await fireEvent.pointerEnter(cards[1]!);
    await fireEvent.pointerLeave(cards[1]!);
    await fireEvent.keyDown(window, { key: "ArrowDown", altKey: true });
    expect(reorderAgentsMock).not.toHaveBeenCalled();
  });

  it("surfaces a rejected reorder as an inline error on the moved card", async () => {
    reorderAgentsMock.mockRejectedValue(new Error("roster changed"));
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: THREE_AGENTS } });
    await fireEvent.keyDown(screen.getAllByTestId("agent-name")[0]!, {
      key: "ArrowDown",
      altKey: true,
    });
    const error = await screen.findByTestId("agent-reorder-error");
    expect(error).toHaveTextContent("roster changed");
    // The error renders under the card that was moved.
    expect(error.closest("[data-agent-id]")).toHaveAttribute("data-agent-id", CLAUDE_AGENT.id);
  });

  // jsdom has no real layout (every rect is zero-height), so a drag past the
  // slop threshold deterministically resolves to "after every other card" —
  // enough to exercise the gesture wiring (slop gate, commit, cancel). The
  // midpoint math itself is covered by the agentReorder unit tests.
  it("grip drag past the slop threshold commits an order on release", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: THREE_AGENTS } });
    const handle = grip(0);
    await fireEvent.pointerDown(handle, { pointerId: 1, button: 0, clientX: 0, clientY: 0 });
    await fireEvent.pointerMove(handle, { pointerId: 1, clientX: 0, clientY: 100 });
    await fireEvent.pointerUp(handle, { pointerId: 1 });
    expect(reorderAgentsMock).toHaveBeenCalledWith(PROJECT_ID, [
      CODEX_AGENT.id,
      ANTIGRAVITY_AGENT.id,
      CLAUDE_AGENT.id,
    ]);
  });

  it("a grip press below the slop threshold commits nothing", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: THREE_AGENTS } });
    const handle = grip(0);
    await fireEvent.pointerDown(handle, { pointerId: 1, button: 0, clientX: 0, clientY: 0 });
    await fireEvent.pointerMove(handle, { pointerId: 1, clientX: 1, clientY: 2 });
    await fireEvent.pointerUp(handle, { pointerId: 1 });
    expect(reorderAgentsMock).not.toHaveBeenCalled();
  });

  it("Escape cancels an in-flight drag without committing", async () => {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: THREE_AGENTS } });
    const handle = grip(0);
    await fireEvent.pointerDown(handle, { pointerId: 1, button: 0, clientX: 0, clientY: 0 });
    await fireEvent.pointerMove(handle, { pointerId: 1, clientX: 0, clientY: 100 });
    await fireEvent.keyDown(window, { key: "Escape" });
    await fireEvent.pointerUp(handle, { pointerId: 1 });
    expect(reorderAgentsMock).not.toHaveBeenCalled();
  });
});

/// One completed reply at 120k of 200k, ending at `endedAt`.
function replyAt(agent: AgentRecord, endedAt: string): Turn {
  return {
    role: "agent",
    turn_id: `turn-${endedAt}`,
    agent_id: agent.id,
    started_at: "2026-05-16T00:00:00Z",
    ended_at: endedAt,
    status: "complete",
    items: [],
    usage: {
      input_tokens: 10,
      output_tokens: 5,
      context_input_tokens: 120_000,
      context_tokens_after_turn: 120_000,
      context_window: 200_000,
    },
  };
}

/// A reopened compaction: the marker the session file yields, in the
/// project's merged conversation rather than the agent's turn list.
function compactionMarker(
  agent: AgentRecord,
  at: string,
  context_after: { tokens: number; window: number | null } | null,
): ConversationItem {
  return {
    kind: "system_marker",
    id: `marker-${at}`,
    agent_id: agent.id,
    at,
    marker: { marker_kind: "compaction", summary: null, context_after },
  };
}

describe("compact context action", () => {
  it.each([
    ["Claude", CLAUDE_AGENT],
    ["Codex", CODEX_AGENT],
  ])("is offered for a %s agent", async (_harness, agent) => {
    const state = await loadState();
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const menu = await openAgentActions();
    expect(within(menu).getByTestId("agent-action-compact")).toBeInTheDocument();
  });

  it("is withheld from an Antigravity agent", async () => {
    // The capability gate, on the surface a user actually touches. Offering it
    // here would produce a refusal at best — and the reason the refusal has to
    // be real is that a `/compact` *prompt* to Antigravity returns a
    // model-authored claim of success while nothing compacted.
    const state = await loadState();
    await state.registerAgent(ANTIGRAVITY_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [ANTIGRAVITY_AGENT] } });

    const menu = await openAgentActions();
    expect(within(menu).queryByTestId("agent-action-compact")).toBeNull();
    // The menu did render — an empty one would pass the assertion above for the
    // wrong reason.
    expect(within(menu).getByTestId("agent-action-rename")).toBeInTheDocument();
  });

  it("dispatches a compaction and registers its pending entry", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-action-compact"));

    await waitFor(() => expect(compactAgentMock).toHaveBeenCalledTimes(1));
    const [agentId, sendId] = compactAgentMock.mock.calls[0]!;
    expect(agentId).toBe(CLAUDE_AGENT.id);
    // The send id is minted here so the queued row has something to cancel with
    // before any `turn_start` carries it back.
    expect(sendId).toMatch(/^[0-9a-f-]{36}$/);
    await waitFor(() => {
      const pending = state.runtimes[CLAUDE_AGENT.id]?.pending_sends ?? [];
      expect(pending).toHaveLength(1);
      expect(pending[0]?.kind).toBe("compaction");
      expect(pending[0]?.send_id).toBe(sendId);
      expect(pending[0]?.queued_at).toBeDefined();
    });
  });

  it("is still offered while the agent is busy, because a compaction queues", async () => {
    // Decision 1. Greying it out would refuse something the backend accepts, and
    // would push the user into watching the agent to catch it idle.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.dispatchUserTurn(
      CLAUDE_AGENT.id,
      "00000000-0000-7000-8000-000000000001",
      "go",
      [],
      "00000000-0000-7000-8000-0000000000d1",
      "2026-05-16T00:00:00Z",
    );

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const menu = await openAgentActions();
    const item = within(menu).getByTestId("agent-action-compact");
    expect(item).toBeInTheDocument();
    expect(item).not.toHaveAttribute("aria-disabled", "true");
  });

  it("moves the context bar to the compaction's post-compaction occupancy", async () => {
    // The user-visible payoff of the whole feature: the bar has to drop. It
    // reads the latest terminal turn carrying usage, and a compaction is exactly
    // that — no sidebar change was needed, which this pins.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 10,
          output_tokens: 5,
          context_input_tokens: 120_000,
          context_tokens_after_turn: 120_000,
          context_window: 200_000,
        },
      },
      {
        role: "agent",
        turn_id: "turn-compaction",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:02Z",
        ended_at: "2026-05-16T00:00:03Z",
        status: "complete",
        kind: "compaction",
        items: [],
        usage: {
          input_tokens: 0,
          output_tokens: 0,
          context_input_tokens: 120_000,
          context_tokens_after_turn: 20_000,
          context_window: 200_000,
        },
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const bar = screen.getByTestId("agent-context-bar");
    expect(bar).toHaveTextContent("Context");
    expect(bar).toHaveTextContent("20k / 200k");
    expect(bar).toHaveTextContent("10%");
  });

  it("leaves the bar unchanged after a compaction that carried no usage", async () => {
    // A *refused* compaction withholds usage entirely, so the previous turn's
    // number is still the truth. Blanking the bar would tell the user their
    // context is unknown when nothing about it changed.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 10,
          output_tokens: 5,
          context_input_tokens: 120_000,
          context_tokens_after_turn: 120_000,
          context_window: 200_000,
        },
      },
      {
        role: "agent",
        turn_id: "turn-compaction",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:02Z",
        ended_at: "2026-05-16T00:00:03Z",
        status: "failed",
        kind: "compaction",
        items: [],
        error: "Not enough messages to compact.",
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const bar = screen.getByTestId("agent-context-bar");
    expect(bar).toHaveTextContent("120k / 200k");
    expect(bar).toHaveTextContent("60%");
  });

  it("moves the bar to a Codex compaction's compacted size, which has no before figure", async () => {
    // The adapter reports only the compacted context's size for Codex, so the
    // row shows no counts, but the bar has what it needs.
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 10,
          output_tokens: 5,
          context_input_tokens: 120_000,
          context_tokens_after_turn: 120_000,
          context_window: 258_400,
        },
      },
      {
        role: "agent",
        turn_id: "turn-compaction",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:02Z",
        ended_at: "2026-05-16T00:00:03Z",
        status: "complete",
        kind: "compaction",
        items: [],
        usage: {
          input_tokens: 0,
          output_tokens: 0,
          context_tokens_after_turn: 9_686,
          context_window: 258_400,
        },
      },
    ];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    const bar = screen.getByTestId("agent-context-bar");
    expect(bar).toHaveTextContent("9.7k / 258k");
    expect(bar).toHaveTextContent("4%");
  });

  it("reads a reopened compaction's size, borrowing the previous reply's window", async () => {
    // After a reopen the compaction row is gone and only its marker remains,
    // newer than the last reply. Claude's session file records the compacted
    // size but no window, so the bar takes the window from the reply before
    // the compaction, the same session's model.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, "2026-05-16T00:00:01Z")];
    workspaceConversations[PROJECT_ID] = {
      items: [
        compactionMarker(CLAUDE_AGENT, "2026-05-16T00:00:02Z", { tokens: 16_627, window: null }),
      ],
      status: "complete",
    };

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const bar = screen.getByTestId("agent-context-bar");
    expect(bar).toHaveTextContent("17k / 200k");
    expect(bar).toHaveTextContent("8%");
  });

  it("notices a compaction in history that loads after the sidebar is on screen", async () => {
    // The real order in the app: the sidebar renders at once, and the saved
    // history finishes loading afterwards. The bar must move when it arrives,
    // not only when it was already there at first render.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, "2026-05-16T00:00:01Z")];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    expect(screen.getByTestId("agent-context-bar")).toHaveTextContent("120k / 200k");

    workspaceConversations[PROJECT_ID] = {
      items: [
        compactionMarker(CLAUDE_AGENT, "2026-05-16T00:00:02Z", { tokens: 16_627, window: null }),
      ],
      status: "complete",
    };

    await waitFor(() =>
      expect(screen.getByTestId("agent-context-bar")).toHaveTextContent("17k / 200k"),
    );
  });

  it("uses a reopened Codex compaction's own window", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [replyAt(CODEX_AGENT, "2026-05-16T00:00:01Z")];
    workspaceConversations[PROJECT_ID] = {
      items: [
        compactionMarker(CODEX_AGENT, "2026-05-16T00:00:02Z", { tokens: 9_874, window: 258_400 }),
      ],
      status: "complete",
    };

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    const bar = screen.getByTestId("agent-context-bar");
    expect(bar).toHaveTextContent("9.9k / 258k");
    expect(bar).toHaveTextContent("4%");
  });

  it("lets a reply after the compaction win, as the newer measurement", async () => {
    // The compaction's figure is where the next reply starts; once that reply
    // has reported, its reading is the current one.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, "2026-05-16T00:00:05Z")];
    workspaceConversations[PROJECT_ID] = {
      items: [
        compactionMarker(CLAUDE_AGENT, "2026-05-16T00:00:02Z", { tokens: 16_627, window: null }),
      ],
      status: "complete",
    };

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("agent-context-bar")).toHaveTextContent("120k / 200k");
  });

  it("ignores a reopened compaction that recorded no size, and another agent's", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, "2026-05-16T00:00:01Z")];
    workspaceConversations[PROJECT_ID] = {
      items: [
        compactionMarker(CLAUDE_AGENT, "2026-05-16T00:00:02Z", null),
        compactionMarker(CODEX_AGENT, "2026-05-16T00:00:03Z", { tokens: 9_874, window: 258_400 }),
      ],
      status: "complete",
    };

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("agent-context-bar")).toHaveTextContent("120k / 200k");
  });

  it("hides the bar when a reopened compaction has no window to borrow", async () => {
    // Nothing before the compaction reported a window, so the figure has no
    // denominator; an invented one would read as a measurement.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    workspaceConversations[PROJECT_ID] = {
      items: [
        compactionMarker(CLAUDE_AGENT, "2026-05-16T00:00:02Z", { tokens: 16_627, window: null }),
      ],
      status: "complete",
    };

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await screen.findAllByTestId("agent-actions-trigger");
    expect(screen.queryByTestId("agent-context-bar")).toBeNull();
  });
});

describe("the context gauge and the compaction limit", () => {
  /// Show `agent` after a turn that left `used` tokens in a `window` its harness
  /// reported.
  async function renderAfterTurn(agent: AgentRecord, used: number, window: number) {
    const state = await loadState();
    await state.registerAgent(agent);
    state.transcripts[agent.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: agent.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 10,
          output_tokens: 5,
          context_tokens_after_turn: used,
          context_window: window,
        },
      },
    ];
    return render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });
  }

  const SONNET: AgentRecord = { ...CLAUDE_AGENT, model: "claude-sonnet-5-6" };
  const UNLISTED: AgentRecord = { ...CLAUDE_AGENT, model: "claude-unlisted" };
  const SOL: AgentRecord = { ...CODEX_AGENT, model: "gpt-6.2-sol" };

  async function gaugeTooltip(): Promise<string | undefined> {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await fireEvent.pointerEnter(screen.getByTestId("agent-context-meter"));
      await vi.advanceTimersByTimeAsync(1100);
      return screen.getByTestId("tooltip-content").textContent?.trim();
    } finally {
      vi.useRealTimers();
    }
  }

  it.each<[string, AgentRecord, number, string, string]>([
    [
      "Claude on Auto",
      { ...SONNET, compaction_limit: "auto" },
      1_000_000,
      "350k / 400k 88%",
      "350k tokens in the conversation, of a 400K compaction limit",
    ],
    [
      "Claude on 1M",
      { ...SONNET, compaction_limit: "1m" },
      1_000_000,
      "350k / 1M 35%",
      "350k tokens in the conversation, of a 1M compaction limit",
    ],
    [
      "Claude on Auto, on a model with no known limit",
      { ...UNLISTED, compaction_limit: "auto" },
      1_000_000,
      "350k / 1M 35%",
      "350k tokens in the conversation, of a 1M context window",
    ],
    [
      "Claude on Auto with no model set",
      { ...CLAUDE_AGENT, compaction_limit: "auto" },
      1_000_000,
      "350k / 1M 35%",
      "350k tokens in the conversation, of a 1M context window",
    ],
    [
      "Claude on a size larger than the window of a model with no known limit",
      { ...UNLISTED, compaction_limit: "1m" },
      500_000,
      "350k / 500k 70%",
      "350k tokens in the conversation, of a 500K context window",
    ],
    [
      "Codex, by the window of its last turn and not its new setting",
      { ...SOL, compaction_limit: "828k" },
      475_000,
      "350k / 475k 74%",
      "350k tokens in the conversation, of a 475K compaction limit",
    ],
    [
      "Codex on 828K",
      { ...SOL, compaction_limit: "828k" },
      828_400,
      "350k / 828k 42%",
      "350k tokens in the conversation, of an 828K compaction limit",
    ],
  ])("reads for %s", async (_name, agent, window, reading, tooltip) => {
    await renderAfterTurn(agent, 350_000, window);
    expect(screen.getByTestId("agent-context-bar")).toHaveTextContent(`Context ${reading}`);
    expect(await gaugeTooltip()).toBe(tooltip);
  });

  it.each([
    [8_000, "of an 8K compaction limit"],
    [11_000, "of an 11K compaction limit"],
    [18_000, "of an 18K compaction limit"],
    [110_000, "of a 110K compaction limit"],
  ])("names a window of %i tokens with the right article", async (window, ending) => {
    await renderAfterTurn(SOL, 5_000, window);
    expect(await gaugeTooltip()).toBe(`5k tokens in the conversation, ${ending}`);
  });

  it("follows a change of limit and of model with no new turn", async () => {
    const agent: AgentRecord = { ...SONNET, compaction_limit: "1m" };
    const { rerender } = await renderAfterTurn(agent, 150_000, 1_000_000);
    const bar = screen.getByTestId("agent-context-bar");
    expect(bar).toHaveTextContent("150k / 1M 15%");

    await rerender({
      projectId: PROJECT_ID,
      agents: [{ ...agent, compaction_limit: "auto" }],
    });
    expect(bar).toHaveTextContent("150k / 400k 38%");

    await rerender({
      projectId: PROJECT_ID,
      agents: [{ ...agent, model: "claude-sonnet-4-6" }],
    });
    expect(bar).toHaveTextContent("150k / 200k 75%");
  });

  it("is hidden while the conversation is larger than the limit, and the menu keeps its actions", async () => {
    await renderAfterTurn({ ...SONNET, compaction_limit: "auto" }, 450_000, 1_000_000);
    expect(screen.getByTestId("sidebar-agent")).toBeInTheDocument();
    expect(screen.queryByTestId("agent-context-bar")).toBeNull();

    await openAgentActions();
    expect(await screen.findByTestId("agent-action-compact")).toHaveTextContent("Compact context");
    expect(screen.getByTestId("agent-action-context-breakdown")).toHaveTextContent(
      "Context breakdown",
    );
  });

  it("takes no keyboard focus", async () => {
    await renderAfterTurn(SONNET, 350_000, 1_000_000);
    expect(screen.getByTestId("agent-context-meter")).not.toHaveAttribute("tabindex");
  });

  it("collapses the card when it is clicked", async () => {
    await expandCard(SONNET.id);
    await renderAfterTurn(SONNET, 350_000, 1_000_000);
    expect(screen.getByTestId("sidebar-agent")).toHaveAttribute("data-collapsed", "false");

    await fireEvent.click(within(screen.getByTestId("agent-context-meter")).getByText("Context"));

    expect(screen.getByTestId("sidebar-agent")).toHaveAttribute("data-collapsed", "true");
  });
});

describe("the compaction limit in Model settings and on the model control", () => {
  function turnOf(agent: AgentRecord, used: number, at = "2026-05-16T00:00:01Z"): Turn {
    return {
      role: "agent",
      turn_id: `turn-${at}`,
      agent_id: agent.id,
      started_at: at,
      ended_at: at,
      status: "complete",
      items: [],
      // No window: the rule needs only the conversation's size.
      usage: { input_tokens: 10, output_tokens: 5, context_tokens_after_turn: used },
    };
  }

  async function renderAt(agent: AgentRecord, used: number | null) {
    const state = await loadState();
    await state.registerAgent(agent);
    if (used !== null) state.transcripts[agent.id] = [turnOf(agent, used)];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });
    return state;
  }

  async function openSettings(): Promise<HTMLSelectElement> {
    await openAgentActions();
    await fireEvent.click(await screen.findByTestId("agent-selection-settings"));
    return screen.findByTestId<HTMLSelectElement>("change-selection-compaction-limit");
  }

  const SONNET: AgentRecord = {
    ...CLAUDE_AGENT,
    model: "sonnet",
    effort: "high",
    model_choices: ["sonnet"],
    effort_choices: ["high"],
  };
  const SOL: AgentRecord = {
    ...CODEX_AGENT,
    model: "gpt-6.2-sol",
    effort: "high",
    model_choices: ["gpt-6.2-sol", "gpt-6.3-astra"],
    effort_choices: ["high"],
    compaction_limit: "auto",
  };
  function noteFor(model: string): string {
    return `Codex may replace older messages with a summary on the next message: the conversation is 400k tokens, and the limit on ${model} is 258K.`;
  }
  const NOTE = noteFor("GPT-6.3 Astra");

  it("saves only the limit when the limit is all that was picked", async () => {
    await renderAt(SONNET, 320_000);
    const limit = await openSettings();
    expect(limit).toHaveValue("1m");
    expect(within(limit).getByRole("option", { name: /^300K/ })).toBeDisabled();

    await fireEvent.change(limit, { target: { value: "auto" } });
    await fireEvent.click(screen.getByTestId("change-save"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(SONNET.id, {
      compaction_limit: "auto",
    });
  });

  it("shows Auto for a saved size the model cannot take, and does not send it back", async () => {
    await renderAt(
      {
        ...SONNET,
        model: "claude-sonnet-4-6",
        model_choices: ["claude-sonnet-4-6"],
        compaction_limit: "500k",
      },
      null,
    );
    expect(await openSettings()).toHaveValue("auto");

    await fireEvent.click(screen.getByTestId("change-selection-effort-choice-medium"));
    await fireEvent.click(screen.getByTestId("change-save"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(SONNET.id, {
      effort_choices: ["high", "medium"],
    });
  });

  it("blocks Save when a reply takes the conversation past the drafted limit", async () => {
    const state = await renderAt(SONNET, 320_000);
    const limit = await openSettings();
    await fireEvent.change(limit, { target: { value: "400k" } });
    expect(screen.getByTestId("change-save")).toBeEnabled();

    state.transcripts[SONNET.id] = [
      turnOf(SONNET, 320_000),
      turnOf(SONNET, 410_000, "2026-05-16T00:00:05Z"),
    ];

    await waitFor(() => expect(screen.getByTestId("change-save")).toBeDisabled());
    expect(screen.getByTestId("change-selection-compaction-limit-room")).toHaveTextContent(
      "The conversation is 410k tokens. The lowest limit you can pick now is 500K.",
    );
    await fireEvent.change(limit, { target: { value: "500k" } });
    expect(screen.getByTestId("change-save")).toBeEnabled();
  });

  it("warns about a model change that leaves no room, and saves it without a limit", async () => {
    await renderAt(SOL, 400_000);
    await openSettings();
    expect(screen.queryByTestId("change-switch-note")).toBeNull();

    await fireEvent.click(screen.getByTestId("change-selection-model-choice-gpt-6.2-sol"));
    expect(screen.getByTestId("change-switch-note").textContent?.trim()).toBe(NOTE);
    await fireEvent.click(screen.getByTestId("change-save"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(SOL.id, {
      model: "gpt-6.3-astra",
      model_choices: ["gpt-6.3-astra"],
    });
  });

  it("blocks Save when a picked limit has room on the opening model and not on the drafted one", async () => {
    await renderAt({ ...SOL, compaction_limit: "828k" }, 300_000);
    const limit = await openSettings();
    await fireEvent.change(limit, { target: { value: "auto" } });
    expect(screen.getByTestId("change-save")).toBeEnabled();

    await fireEvent.click(screen.getByTestId("change-selection-model-choice-gpt-6.2-sol"));
    expect(limit).toHaveValue("auto");
    expect(screen.getByTestId("change-save")).toBeDisabled();

    await fireEvent.change(limit, { target: { value: "475k" } });
    await fireEvent.click(screen.getByTestId("change-save"));
    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(SOL.id, {
      model: "gpt-6.3-astra",
      model_choices: ["gpt-6.3-astra"],
      compaction_limit: "475k",
    });
  });

  it.each<[string, string[], string | null]>([
    ["replaces the effort with one the model takes", ["ultra", "max"], "max"],
    ["clears the effort when no quick choice fits the model", ["ultra"], null],
  ])(
    "shows the note when the model change also %s, and saves both",
    async (_name, effort_choices, effort) => {
      await renderAt(
        { ...SOL, effort: "ultra", model_choices: ["gpt-6.2-sol", "gpt-6-luna"], effort_choices },
        400_000,
      );
      await openSettings();
      await fireEvent.click(screen.getByTestId("change-selection-model-choice-gpt-6.2-sol"));

      expect(screen.getByTestId("change-switch-note").textContent?.trim()).toBe(
        noteFor("GPT-6 Luna"),
      );
      expect(screen.queryByTestId("change-selection-invalid")).toBeNull();
      await fireEvent.click(screen.getByTestId("change-save"));

      expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(SOL.id, {
        model: "gpt-6-luna",
        model_choices: ["gpt-6-luna"],
        effort,
      });
    },
  );

  it("restores a saved setting that only counts as Auto when Auto is picked again", async () => {
    // A name this version does not list, on a conversation past Auto's limit.
    await renderAt({ ...SOL, model: "gpt-6.3-astra", compaction_limit: "700k" }, 300_000);
    const limit = await openSettings();
    expect(limit).toHaveValue("auto");

    await fireEvent.change(limit, { target: { value: "475k" } });
    await fireEvent.change(limit, { target: { value: "auto" } });
    expect(limit).toHaveValue("auto");
    await fireEvent.click(screen.getByTestId("change-save"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(SOL.id, {});
  });

  async function chipTooltip(): Promise<string | undefined> {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await fireEvent.pointerEnter(screen.getByTestId("agent-model-chip"));
      await vi.advanceTimersByTimeAsync(1100);
      return screen.getByTestId("tooltip-content").textContent?.trim();
    } finally {
      vi.useRealTimers();
    }
  }

  it.each<[string, AgentRecord, number | null, string]>([
    ["no room", SOL, 400_000, `Switch to GPT-6.3 Astra — ${NOTE}`],
    [
      "a size equal to the limit",
      SOL,
      258_400,
      "Switch to GPT-6.3 Astra — Codex may replace older messages with a summary on the next message: the conversation is 258k tokens, and the limit on GPT-6.3 Astra is 258K.",
    ],
    [
      "a Claude agent whose size the other model cannot take",
      { ...SONNET, model_choices: ["sonnet", "claude-sonnet-4-6"], compaction_limit: "500k" },
      250_000,
      "Switch to claude-sonnet-4-6 — Claude Code may replace older messages with a summary on the next message: the conversation is 250k tokens, and the limit on claude-sonnet-4-6 is 200K.",
    ],
    ["room", SOL, 258_399, "Switch to GPT-6.3 Astra"],
    [
      "a size that leaves room",
      { ...SOL, compaction_limit: "828k" },
      400_000,
      "Switch to GPT-6.3 Astra",
    ],
    ["no known size", SOL, null, "Switch to GPT-6.3 Astra"],
  ])("the two-choice control's tooltip, with %s", async (_name, agent, used, expected) => {
    await renderAt(agent, used);
    expect(await chipTooltip()).toBe(expected);
    expect(screen.getByTestId("agent-model-chip")).toHaveAccessibleName(
      expect.stringContaining(expected),
    );
  });

  it("puts the effort note before the compaction note", async () => {
    await renderAt(
      {
        ...SOL,
        effort: "ultra",
        model_choices: ["gpt-6.2-sol", "gpt-6-luna"],
        effort_choices: ["ultra", "max"],
      },
      400_000,
    );
    expect(await chipTooltip()).toBe(
      `Switch to GPT-6 Luna — effort becomes Max — ${noteFor("GPT-6 Luna")}`,
    );
  });

  it("puts the note on the menu items it applies to", async () => {
    await renderAt(
      { ...SOL, model_choices: ["gpt-6.2-sol", "gpt-6.3-astra", "gpt-6.1-terra"] },
      400_000,
    );
    await fireEvent.click(screen.getByTestId("agent-model-chip"));

    expect(
      (await screen.findByTestId("agent-model-option-gpt-6.3-astra")).textContent?.trim(),
    ).toBe(`GPT-6.3 Astra — ${NOTE}`);
    expect(screen.getByTestId("agent-model-option-gpt-6.1-terra").textContent?.trim()).toBe(
      "GPT-6.1 Terra",
    );
  });
});

describe("the compaction limit control on the card", () => {
  const SONNET: AgentRecord = {
    ...CLAUDE_AGENT,
    model: "sonnet",
    effort: "high",
    model_choices: ["sonnet"],
    effort_choices: ["high"],
  };
  const SOL: AgentRecord = {
    ...CODEX_AGENT,
    model: "gpt-6.2-sol",
    effort: "high",
    model_choices: ["gpt-6.2-sol"],
    effort_choices: ["high"],
  };

  function turnOf(agent: AgentRecord, used: number, at = "2026-05-16T00:00:01Z"): Turn {
    return {
      role: "agent",
      turn_id: `turn-${at}`,
      agent_id: agent.id,
      started_at: at,
      ended_at: at,
      status: "complete",
      items: [],
      usage: { input_tokens: 10, output_tokens: 5, context_tokens_after_turn: used },
    };
  }

  async function renderAt(agent: AgentRecord, used: number | null = null) {
    const state = await loadState();
    await state.registerAgent(agent);
    if (used !== null) state.transcripts[agent.id] = [turnOf(agent, used)];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });
    return state;
  }

  async function openMenu(): Promise<HTMLElement> {
    await fireEvent.click(screen.getByTestId("agent-limit-chip"));
    return screen.findByTestId("agent-limit-menu");
  }

  function optionsIn(menu: HTMLElement): { text: string; available: boolean }[] {
    return within(menu)
      .getAllByRole("menuitem")
      .map((item) => ({
        text: item.textContent?.trim() ?? "",
        available: !item.hasAttribute("data-disabled"),
      }));
  }

  it.each<[string, AgentRecord, string, string]>([
    ["a size", { ...SONNET, compaction_limit: "500k" }, "500K", "Compaction limit: 500K"],
    [
      "Auto, with its number in the name only",
      { ...SONNET, compaction_limit: "auto" },
      "Auto",
      "Compaction limit: Auto (400K)",
    ],
    ["a Codex size", { ...SOL, compaction_limit: "828k" }, "828K", "Compaction limit: 828K"],
    [
      "Auto for a saved name the table does not hold",
      { ...SOL, compaction_limit: "700k" },
      "Auto",
      "Compaction limit: Auto (475K)",
    ],
    [
      "Auto without a number on an unlisted model",
      { ...SONNET, model: "claude-unlisted", compaction_limit: "auto" },
      "Auto",
      "Compaction limit: Auto",
    ],
  ])("shows %s", async (_name, agent, text, name) => {
    await renderAt(agent);
    const chip = screen.getByTestId("agent-limit-chip");
    expect(chip.textContent?.trim()).toBe(text);
    expect(chip).toHaveAccessibleName(name);
  });

  it("lists every option for Claude Code and marks the one in effect", async () => {
    await renderAt(SONNET);
    expect(optionsIn(await openMenu())).toEqual([
      { text: "Auto (400K)", available: true },
      { text: "300K", available: true },
      { text: "400K", available: true },
      { text: "500K", available: true },
      { text: "1M, current", available: true },
    ]);
  });

  it("lists every option for Codex and marks the one in effect", async () => {
    await renderAt(SOL);
    expect(optionsIn(await openMenu())).toEqual([
      { text: "Auto (475K), current", available: true },
      { text: "475K", available: true },
      { text: "828K", available: true },
    ]);
  });

  it("saves only the limit as soon as one is picked", async () => {
    await renderAt(SONNET);
    await openMenu();
    await fireEvent.click(screen.getByTestId("agent-limit-option-500k"));

    expect(setAgentSelectionMock).toHaveBeenCalledExactlyOnceWith(SONNET.id, {
      compaction_limit: "500k",
    });
  });

  it("saves nothing when the option in effect is picked", async () => {
    // A saved size the model cannot take counts as Auto. Picking Auto keeps it.
    await renderAt({ ...SOL, compaction_limit: "700k" });
    await openMenu();
    await fireEvent.click(screen.getByTestId("agent-limit-option-auto"));

    expect(setAgentSelectionMock).not.toHaveBeenCalled();
  });

  it("makes each limit the conversation has reached unavailable, except the one in effect", async () => {
    await renderAt({ ...SONNET, compaction_limit: "300k" }, 400_000);
    expect(optionsIn(await openMenu())).toEqual([
      { text: "Auto (400K) · Would compact now", available: false },
      { text: "300K, current", available: true },
      { text: "400K · Would compact now", available: false },
      { text: "500K", available: true },
      { text: "1M", available: true },
    ]);

    await fireEvent.click(screen.getByTestId("agent-limit-option-400k"));
    expect(setAgentSelectionMock).not.toHaveBeenCalled();
  });

  it("checks a pick against a reply that arrives while the menu is open", async () => {
    const state = await renderAt(SONNET, 320_000);
    await openMenu();
    const option = screen.getByTestId("agent-limit-option-400k");
    expect(option).not.toHaveAttribute("data-disabled");

    state.transcripts[SONNET.id] = [
      turnOf(SONNET, 320_000),
      turnOf(SONNET, 410_000, "2026-05-16T00:00:05Z"),
    ];
    await fireEvent.click(option);

    expect(setAgentSelectionMock).not.toHaveBeenCalled();
    await waitFor(() =>
      expect(screen.getByTestId("agent-limit-option-400k")).toHaveTextContent(
        "400K · Would compact now",
      ),
    );
  });

  it("is a label, not a menu, when the model takes only Auto", async () => {
    await renderAt({
      ...SONNET,
      model: "claude-sonnet-4-6",
      model_choices: ["claude-sonnet-4-6"],
      compaction_limit: "500k",
    });
    const chip = screen.getByTestId("agent-limit-chip");
    expect(chip.tagName).toBe("SPAN");
    expect(chip.textContent?.trim()).toBe("Auto");
    expect(chip).toHaveAccessibleName("Compaction limit: Auto (200K)");
  });

  it("shows the saved size again when the agent is back on a model it fits", async () => {
    const onSonnet46: AgentRecord = {
      ...SONNET,
      model: "claude-sonnet-4-6",
      model_choices: ["sonnet", "claude-sonnet-4-6"],
      compaction_limit: "500k",
    };
    const state = await loadState();
    await state.registerAgent(onSonnet46);
    const { rerender } = render(Sidebar, {
      props: { projectId: PROJECT_ID, agents: [onSonnet46] },
    });
    expect(screen.getByTestId("agent-limit-chip")).toHaveTextContent("Auto");

    await rerender({ projectId: PROJECT_ID, agents: [{ ...onSonnet46, model: "sonnet" }] });

    expect(screen.getByTestId("agent-limit-chip")).toHaveTextContent("500K");
    expect(optionsIn(await openMenu())).toContainEqual({ text: "500K, current", available: true });
  });

  it("is shown for an agent with no model, effort or quick choices", async () => {
    await renderAt(CLAUDE_AGENT);
    expect(screen.getByTestId("agent-selection-default")).toBeInTheDocument();
    expect(screen.getByTestId("agent-limit-chip")).toHaveTextContent("1M");
  });

  it("is absent for Antigravity", async () => {
    await renderAt({
      ...ANTIGRAVITY_AGENT,
      model: "gemini-4-carbon",
      model_choices: ["gemini-4-carbon"],
    });
    expect(screen.getByTestId("agent-model-chip")).toBeInTheDocument();
    expect(screen.queryByTestId("agent-limit-chip")).toBeNull();
  });

  it("is disabled while another control of the card is saving", async () => {
    const pending = deferred();
    setAgentSelectionMock.mockReturnValueOnce(pending.promise);
    await renderAt({ ...SONNET, model_choices: ["sonnet", "opus"] });

    await fireEvent.click(screen.getByTestId("agent-model-chip"));
    expect(screen.getByTestId("agent-limit-chip")).toBeDisabled();
    pending.resolve(undefined);
    await waitFor(() => expect(screen.getByTestId("agent-limit-chip")).toBeEnabled());
  });
});

describe("history Retry", () => {
  async function failedHistory(): Promise<void> {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.runtimes[CODEX_AGENT.id] = {
      ...state.runtimes[CODEX_AGENT.id]!,
      hydration_status: "failed",
      hydration_error: "unreadable",
    };
  }

  it("retries the agent's history when it is allowed", async () => {
    await failedHistory();
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    await fireEvent.click(screen.getByTestId("agent-hydration-retry"));

    expect(retryAgentHistoryMock).toHaveBeenCalledExactlyOnceWith(CODEX_AGENT.id);
  });

  it("is unavailable while the agent is replying, says why, and does nothing", async () => {
    // A reread while a reply is still being written would show it twice.
    await failedHistory();
    historyRetryBlockMock.mockReturnValue("Retry is available once bob has finished replying.");
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });
    const retry = screen.getByTestId("agent-hydration-retry");

    expect(retry).toHaveAttribute("aria-disabled", "true");
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await fireEvent.pointerEnter(retry);
      await vi.advanceTimersByTimeAsync(1100);
      expect(screen.getByTestId("tooltip-content")).toHaveTextContent(
        "Retry is available once bob has finished replying.",
      );
    } finally {
      vi.useRealTimers();
    }
    await fireEvent.click(retry);
    expect(retryAgentHistoryMock).not.toHaveBeenCalled();
  });
});

describe("fork action", () => {
  const FORK: AgentRecord = {
    ...CODEX_AGENT,
    id: "00000000-0000-7000-8000-000000000bbc",
    name: "bob-fork",
    created_at: "2026-05-16T00:00:05Z",
  };

  /// The tooltip a menu item shows on hover: the reason a disabled item gives.
  async function hoverTooltip(item: HTMLElement): Promise<string> {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await fireEvent.pointerEnter(item);
      await vi.advanceTimersByTimeAsync(1100);
      return screen.getByTestId("tooltip-content").textContent ?? "";
    } finally {
      vi.useRealTimers();
    }
  }

  /// Register `agent` with one completed turn, so it has a session to fork.
  async function registerWithHistory(agent: AgentRecord): Promise<void> {
    const state = await loadState();
    await state.registerAgent(agent);
    state.transcripts[agent.id] = [
      {
        role: "agent",
        turn_id: "turn-1",
        agent_id: agent.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
      },
    ];
  }

  async function forkItem(agent: AgentRecord): Promise<HTMLElement> {
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });
    const menu = await openAgentActions();
    return within(menu).getByTestId("agent-action-fork");
  }

  it("is offered for a Codex agent", async () => {
    await registerWithHistory(CODEX_AGENT);

    const item = await forkItem(CODEX_AGENT);

    expect(item).toHaveTextContent("Fork");
    expect(item).not.toHaveAttribute("data-disabled");
    expect(await hoverTooltip(item)).toContain("Nothing is sent.");
  });

  it.each([
    ["Claude Code", CLAUDE_AGENT],
    ["Antigravity", ANTIGRAVITY_AGENT],
  ])("is withheld from a %s agent", async (_harness, agent) => {
    // Claude refuses to fork without a prompt, so its branch exists only as a
    // turn and its Fork is the compose box's. Antigravity can't fork on request.
    const state = await loadState();
    await state.registerAgent(agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const menu = await openAgentActions();
    expect(within(menu).queryByTestId("agent-action-fork")).toBeNull();
    expect(within(menu).getByTestId("agent-action-rename")).toBeInTheDocument();
  });

  it("is unavailable while the agent is working, and says why", async () => {
    const state = await loadState();
    await registerWithHistory(CODEX_AGENT);
    const runtime = state.runtimes[CODEX_AGENT.id];
    if (runtime === undefined) throw new Error("expected a runtime");
    state.runtimes[CODEX_AGENT.id] = { ...runtime, run_status: "processing" };

    const item = await forkItem(CODEX_AGENT);

    expect(item).toHaveAttribute("data-disabled");
    expect(await hoverTooltip(item)).toContain(
      "bob is busy — its conversation must stop changing before you can branch.",
    );
    await fireEvent.click(item);
    expect(forkAgentWithoutSendingMock).not.toHaveBeenCalled();
  });

  it("is unavailable until the project's history has loaded, and says why", async () => {
    // A fork made while the project loads could show no earlier conversation
    // and no error, and a menu fork sends no turn that would reload it later.
    await registerWithHistory(CODEX_AGENT);
    workspaceConversations[PROJECT_ID] = { items: [], status: "loading" };

    const item = await forkItem(CODEX_AGENT);

    expect(item).toHaveAttribute("data-disabled");
    expect(await hoverTooltip(item)).toContain(
      "Fork is available once the project's history has loaded.",
    );
  });

  it("is unavailable for an agent with no session yet, and says why", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    const runtime = state.runtimes[CODEX_AGENT.id];
    if (runtime === undefined) throw new Error("expected a runtime");
    // Loaded, empty and with no Codex session id: the agent has never been
    // sent anything.
    state.runtimes[CODEX_AGENT.id] = { ...runtime, hydration_status: "complete" };

    const item = await forkItem(CODEX_AGENT);

    expect(item).toHaveAttribute("data-disabled");
    expect(await hoverTooltip(item)).toContain("bob has no session to branch from yet");
  });

  it("is offered for an agent with a Codex session id even when none of it shows", async () => {
    // A Codex fork whose earlier conversation can't be shown, sent nothing
    // yet: its transcript is empty, but Codex recorded its session.
    const withSession: AgentRecord = {
      ...CODEX_AGENT,
      session_locator: { codex: { thread_id: "thread-b", partition_date: "2026-10-11" } },
    };
    const state = await loadState();
    await state.registerAgent(withSession);
    expect(state.runtimes[withSession.id]?.hydration_status).toBe("complete");

    const item = await forkItem(withSession);

    expect(item).not.toHaveAttribute("data-disabled");
  });

  it("is unavailable while another compose operation holds the project, and says why", async () => {
    // A send waiting on a browser sign-in holds the claim with no time limit,
    // so a click that silently did nothing would look broken.
    await registerWithHistory(CODEX_AGENT);
    const ops = await import("$lib/state/composeOperations.svelte");
    ops.beginOperation(PROJECT_ID, { kind: "prompt_send" });

    const item = await forkItem(CODEX_AGENT);

    expect(item).toHaveAttribute("data-disabled");
    expect(await hoverTooltip(item)).toContain(
      "Another send in this project is still in progress.",
    );
    await fireEvent.click(item);
    expect(forkAgentWithoutSendingMock).not.toHaveBeenCalled();
  });

  it("is unavailable while a workflow is running in the project, and says why", async () => {
    // Creating the fork locks the original's session for about a second, and a
    // workflow step sent to it then would be refused and fail the run. A failed
    // run left on screen runs nothing, so it doesn't block.
    await registerWithHistory(CODEX_AGENT);
    const { workflowRuns } = await import("$lib/state/workflows.svelte");
    const run: WorkflowRunInfo = {
      run_id: "run-1",
      workflow: "review",
      step: 0,
      total: 2,
      status: "running",
      reason: null,
      steps: [],
    };
    workflowRuns[PROJECT_ID] = [run];

    const item = await forkItem(CODEX_AGENT);

    expect(item).toHaveAttribute("data-disabled");
    expect(await hoverTooltip(item)).toContain(
      "Fork is available once the workflow running in this project has finished.",
    );
    await fireEvent.click(item);
    expect(forkAgentWithoutSendingMock).not.toHaveBeenCalled();

    workflowRuns[PROJECT_ID] = [{ ...run, status: "failed", reason: "step failed" }];
    await waitFor(() => expect(item).not.toHaveAttribute("data-disabled"));
  });

  it("forks through the shared path, holding the compose claim until the fork exists", async () => {
    const state = await loadState();
    const ops = await import("$lib/state/composeOperations.svelte");
    await registerWithHistory(CODEX_AGENT);
    const creation = deferred<AgentRecord>();
    forkAgentWithoutSendingMock.mockReturnValue(creation.promise);

    await fireEvent.click(await forkItem(CODEX_AGENT));

    expect(forkAgentWithoutSendingMock).toHaveBeenCalledExactlyOnceWith(CODEX_AGENT.id);
    expect(ops.operationFor(PROJECT_ID)).toMatchObject({
      kind: "menu_fork",
      sourceId: CODEX_AGENT.id,
    });
    expect(await screen.findByTestId("agent-fork-pending")).toHaveTextContent(
      "Creating a fork of bob…",
    );
    // A second fork can't start while the first is being created.
    const menu = await openAgentActions();
    const again = within(menu).getByTestId("agent-action-fork");
    expect(again).toHaveAttribute("data-disabled");
    expect(await hoverTooltip(again)).toContain("A fork is already being created in this project.");

    creation.resolve(FORK);

    await waitFor(() => expect(ops.operationFor(PROJECT_ID)).toBeUndefined());
    expect(screen.queryByTestId("agent-fork-pending")).toBeNull();
    expect(screen.queryByTestId("agent-fork-error")).toBeNull();
    expect(state.runtimes[CODEX_AGENT.id]?.pending_sends ?? []).toEqual([]);
  });

  it("shows a failed creation on the agent's card and releases the compose claim", async () => {
    const ops = await import("$lib/state/composeOperations.svelte");
    await registerWithHistory(CODEX_AGENT);
    forkAgentWithoutSendingMock.mockRejectedValue(
      new Error("Codex exited with status 1: no rollout found"),
    );

    await fireEvent.click(await forkItem(CODEX_AGENT));

    expect(await screen.findByTestId("agent-fork-error")).toHaveTextContent(
      "Couldn't fork bob: Codex exited with status 1: no rollout found",
    );
    expect(ops.operationFor(PROJECT_ID)).toBeUndefined();
    expect(ops.outcomeFor(PROJECT_ID)).toBeUndefined();
  });
});

describe("context breakdown", () => {
  function seedContextBar(state: Awaited<ReturnType<typeof loadState>>, agent: AgentRecord): void {
    state.transcripts[agent.id] = [
      {
        role: "agent",
        turn_id: `turn-1-${agent.id}`,
        agent_id: agent.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 10,
          output_tokens: 5,
          context_input_tokens: 120_000,
          context_tokens_after_turn: 120_000,
          context_window: 200_000,
        },
      },
    ];
  }

  it("offers the chevron beside the meter it explains, for a Claude agent", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const bar = await screen.findByTestId("agent-context-bar");
    expect(within(bar).getByTestId("agent-context-breakdown-button")).toBeInTheDocument();
  });

  it.each([
    ["codex", CODEX_AGENT],
    ["antigravity", ANTIGRAVITY_AGENT],
  ])("withholds the chevron and the menu item from a %s agent", async (_harness, agent) => {
    // Both harnesses report context, so the bar renders and only the
    // affordances must be absent — which is what makes this a gate test rather
    // than an absent-bar test. What stands behind the gate is a `/context`
    // prompt answered with invented figures.
    const state = await loadState();
    await state.registerAgent(agent);
    seedContextBar(state, agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const bar = await screen.findByTestId("agent-context-bar");
    expect(within(bar).queryByTestId("agent-context-breakdown-button")).toBeNull();
    const menu = await openAgentActions();
    expect(within(menu).queryByTestId("agent-action-context-breakdown")).toBeNull();
  });

  it("blocks archive work actions while keeping a saved context breakdown readable", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    workspaceProjects.list = [
      {
        id: PROJECT_ID,
        name: "archived",
        directory: "/fixture",
        directory_available: true,
        created_at: CLAUDE_AGENT.created_at,
        last_activity: CLAUDE_AGENT.created_at,
        archived: true,
      },
    ];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] } });
    expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("aria-disabled", "true");
    expect(screen.getByTestId("agent-compact-button")).toBeDisabled();
    expect(screen.getByTestId("agent-context-breakdown-button")).toBeDisabled();

    const claudeMenu = await openAgentActions();
    expect(within(claudeMenu).getByTestId("agent-action-compact")).toHaveAttribute("data-disabled");
    expect(within(claudeMenu).getByTestId("agent-action-context-breakdown")).toHaveAttribute(
      "data-disabled",
    );
    await fireEvent.keyDown(document, { key: "Escape" });
    const codexMenu = await openAgentActions(1);
    expect(within(codexMenu).getByTestId("agent-action-fork")).toHaveAttribute("data-disabled");
    await fireEvent.keyDown(document, { key: "Escape" });

    const runtime = state.runtimes[CLAUDE_AGENT.id]!;
    state.runtimes[CLAUDE_AGENT.id] = {
      ...runtime,
      last_context_report: {
        model: "claude-fable-5-1",
        total_tokens: 48_000,
        max_tokens: 200_000,
        categories: [{ name: "Messages", tokens: 48_000, kind: "used" }],
        raw: "## Context Usage",
      },
    };
    await fireEvent.click(screen.getByTestId("agent-context-breakdown-button"));
    expect(await screen.findByTestId("context-breakdown-usage")).toBeInTheDocument();
    expect(contextReportAgentMock).not.toHaveBeenCalled();
    expect(compactAgentMock).not.toHaveBeenCalled();
    expect(forkAgentWithoutSendingMock).not.toHaveBeenCalled();
  });

  it("opens the panel and refreshes immediately from the context icon", async () => {
    // Opening is the refresh: the panel has no button, so every open asks the
    // harness for a current breakdown and the spinner reports the wait.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    const runtime = state.runtimes[CLAUDE_AGENT.id];
    if (runtime === undefined) throw new Error("expected a runtime");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...runtime,
      last_context_report: {
        model: "claude-fable-5-1",
        total_tokens: 48_000,
        max_tokens: 200_000,
        categories: [{ name: "Messages", tokens: 48_000, kind: "used" }],
        raw: "## Context Usage",
      },
    };
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await fireEvent.click(await screen.findByTestId("agent-context-breakdown-button"));

    const panel = await screen.findByTestId("context-breakdown");
    expect(within(panel).getByTestId("context-breakdown-loading")).toHaveTextContent(
      "Context refresh queued…",
    );
    // The agent's previous breakdown is withheld until the new one lands, so
    // the panel never shows numbers it is about to swap out.
    expect(within(panel).queryByTestId("context-breakdown-usage")).toBeNull();
    expect(contextReportAgentMock).toHaveBeenCalledWith(CLAUDE_AGENT.id, expect.any(String));
  });

  it("refuses a breakdown while the agent is busy, from both entry points", async () => {
    // Opening is what dispatches, and a report shares the agent's FIFO with
    // sends — so on a busy agent the panel would be a bare spinner until the
    // in-flight turn and every queued send finished.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    const runtime = state.runtimes[CLAUDE_AGENT.id];
    if (runtime === undefined) throw new Error("expected a runtime");
    state.runtimes[CLAUDE_AGENT.id] = { ...runtime, run_status: "processing" };

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(await screen.findByTestId("agent-context-breakdown-button")).toBeDisabled();
    const menu = await openAgentActions();
    expect(within(menu).getByTestId("agent-action-context-breakdown")).toHaveAttribute(
      "data-disabled",
    );
    expect(contextReportAgentMock).not.toHaveBeenCalled();
  });

  it("stays available for an agent that has no dispatch state yet", async () => {
    // `run_status` is the dispatch lifecycle, so its absence means idle, not
    // busy — an agent just restored on project open has never dispatched.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    delete state.runtimes[CLAUDE_AGENT.id];

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(await screen.findByTestId("agent-context-breakdown-button")).toBeEnabled();
  });

  it("still opens while this agent's own report is the thing occupying it", async () => {
    // The dispatch itself makes the agent busy, so gating on idle alone would
    // strand the user outside the panel their own report is filling.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    const runtime = state.runtimes[CLAUDE_AGENT.id];
    if (runtime === undefined) throw new Error("expected a runtime");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...runtime,
      run_status: "processing",
      context_report_request: { send_id: "already-running", phase: "running" },
    };

    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const button = await screen.findByTestId("agent-context-breakdown-button");
    expect(button).toBeEnabled();
    await fireEvent.click(button);

    expect(await screen.findByTestId("context-breakdown-loading")).toBeInTheDocument();
    // Riding the run already in flight, not starting a second one.
    expect(contextReportAgentMock).not.toHaveBeenCalled();
  });

  it("opens and starts the initial analysis immediately from the agent menu", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const menu = await openAgentActions();
    await fireEvent.click(within(menu).getByTestId("agent-action-context-breakdown"));

    expect(await screen.findByTestId("context-breakdown-loading")).toHaveTextContent(
      "Context analysis queued…",
    );
    expect(contextReportAgentMock).toHaveBeenCalledWith(CLAUDE_AGENT.id, expect.any(String));
  });

  it("does not dispatch a second report when reopening one already in flight", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const runtime = state.runtimes[CLAUDE_AGENT.id];
    if (runtime === undefined) throw new Error("expected a runtime");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...runtime,
      context_report_request: { send_id: "already-running", phase: "running" },
    };
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const menu = await openAgentActions();
    await fireEvent.click(within(menu).getByTestId("agent-action-context-breakdown"));

    expect(await screen.findByTestId("context-breakdown-loading")).toBeInTheDocument();
    expect(contextReportAgentMock).not.toHaveBeenCalled();
  });
});

describe("compact button on the context bar", () => {
  /// The button lives inside the context bar, which only renders once a turn
  /// has reported occupancy — so every test here needs one.
  function seedContextBar(state: Awaited<ReturnType<typeof loadState>>, agent: AgentRecord): void {
    state.transcripts[agent.id] = [
      {
        role: "agent",
        turn_id: `turn-1-${agent.id}`,
        agent_id: agent.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [],
        usage: {
          input_tokens: 10,
          output_tokens: 5,
          context_input_tokens: 120_000,
          context_tokens_after_turn: 120_000,
          context_window: 200_000,
        },
      },
    ];
  }

  it.each([
    ["Claude", CLAUDE_AGENT],
    ["Codex", CODEX_AGENT],
  ])("is offered for a %s agent, beside the bar it acts on", async (_harness, agent) => {
    const state = await loadState();
    await state.registerAgent(agent);
    seedContextBar(state, agent);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [agent] } });

    const bar = await screen.findByTestId("agent-context-bar");
    expect(within(bar).getByTestId("agent-compact-button")).toBeInTheDocument();
  });

  it("is withheld from an Antigravity agent", async () => {
    // The same capability gate the menu item carries. The bar renders from the
    // seeded usage, so only the button must be absent — which is what makes
    // this a real gate test rather than an absent-bar test.
    const state = await loadState();
    await state.registerAgent(ANTIGRAVITY_AGENT);
    seedContextBar(state, ANTIGRAVITY_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [ANTIGRAVITY_AGENT] } });

    const bar = await screen.findByTestId("agent-context-bar");
    expect(within(bar).queryByTestId("agent-compact-button")).toBeNull();
  });

  it("does not render for a Claude agent whose context is unknown", async () => {
    // No bar, no button: the affordance is anchored to the measurement, and a
    // fresh agent pre-first-turn has none.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await screen.findAllByTestId("agent-actions-trigger");
    expect(screen.queryByTestId("agent-context-bar")).toBeNull();
    expect(screen.queryByTestId("agent-compact-button")).toBeNull();
  });

  it("arms on the first click without dispatching", async () => {
    // The safety property the whole two-step exists for: a compaction spends a
    // turn's tokens and cannot be undone, so one stray click must cost nothing.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const button = await screen.findByTestId("agent-compact-button");
    expect(button).toHaveAttribute("data-armed", "false");
    await fireEvent.click(button);

    await waitFor(() =>
      expect(screen.getByTestId("agent-compact-button")).toHaveAttribute("data-armed", "true"),
    );
    expect(compactAgentMock).not.toHaveBeenCalled();
    // The label moves with the state, so a screen-reader user is told what the
    // next click does rather than being handed the same button twice.
    expect(screen.getByTestId("agent-compact-button")).toHaveAccessibleName("Compact now");
  });

  it("dispatches on the second click and returns to rest", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const button = await screen.findByTestId("agent-compact-button");
    await fireEvent.click(button);
    await fireEvent.click(await screen.findByTestId("agent-compact-button"));

    await waitFor(() => expect(compactAgentMock).toHaveBeenCalledTimes(1));
    const [agentId, sendId] = compactAgentMock.mock.calls[0]!;
    expect(agentId).toBe(CLAUDE_AGENT.id);
    expect(sendId).toMatch(/^[0-9a-f-]{36}$/);
    await waitFor(() => {
      const pending = state.runtimes[CLAUDE_AGENT.id]?.pending_sends ?? [];
      expect(pending).toHaveLength(1);
      expect(pending[0]?.kind).toBe("compaction");
      expect(pending[0]?.send_id).toBe(sendId);
    });
    // Disarmed after firing, so the next click starts the two-step over rather
    // than queueing a second compaction on one more click.
    await waitFor(() =>
      expect(screen.getByTestId("agent-compact-button")).toHaveAttribute("data-armed", "false"),
    );
  });

  it("disarms when the pointer leaves, so a later click re-arms instead of firing", async () => {
    // Walking away is the undo. Without it the button stays armed indefinitely
    // and a click minutes later — on what looks like an ordinary icon — spends
    // a turn.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const button = await screen.findByTestId("agent-compact-button");
    await fireEvent.click(button);
    await fireEvent.pointerLeave(screen.getByTestId("agent-compact-button"));

    await waitFor(() =>
      expect(screen.getByTestId("agent-compact-button")).toHaveAttribute("data-armed", "false"),
    );
    await fireEvent.click(screen.getByTestId("agent-compact-button"));
    await waitFor(() =>
      expect(screen.getByTestId("agent-compact-button")).toHaveAttribute("data-armed", "true"),
    );
    expect(compactAgentMock).not.toHaveBeenCalled();
  });

  it("disarms on blur, so a keyboard user who tabs away doesn't leave it armed", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const button = await screen.findByTestId("agent-compact-button");
    await fireEvent.click(button);
    await fireEvent.blur(screen.getByTestId("agent-compact-button"));

    await waitFor(() =>
      expect(screen.getByTestId("agent-compact-button")).toHaveAttribute("data-armed", "false"),
    );
    expect(compactAgentMock).not.toHaveBeenCalled();
  });

  it("arms one agent at a time", async () => {
    // Two Claude agents: arming one must not arm the other, or a confirm click
    // aimed at the first would fire the second.
    const state = await loadState();
    const second: AgentRecord = {
      ...CLAUDE_AGENT,
      id: "00000000-0000-7000-8000-00000000ca02",
      name: "claude-two",
    };
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(second);
    seedContextBar(state, CLAUDE_AGENT);
    seedContextBar(state, second);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, second] } });

    const buttons = await screen.findAllByTestId("agent-compact-button");
    expect(buttons).toHaveLength(2);
    await fireEvent.click(buttons[0]!);

    await waitFor(() => {
      const [first, other] = screen.getAllByTestId("agent-compact-button");
      expect(first).toHaveAttribute("data-armed", "true");
      expect(other).toHaveAttribute("data-armed", "false");
    });

    // Clicking the other one arms it — it does not inherit the first's confirm.
    await fireEvent.click(screen.getAllByTestId("agent-compact-button")[1]!);
    await waitFor(() =>
      expect(screen.getAllByTestId("agent-compact-button")[1]!).toHaveAttribute(
        "data-armed",
        "true",
      ),
    );
    expect(compactAgentMock).not.toHaveBeenCalled();
  });

  it("queues like the menu action while the agent is busy", async () => {
    // Decision 1 on this surface too: never disabled mid-turn, because the
    // backend accepts it and queues it.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedContextBar(state, CLAUDE_AGENT);
    state.dispatchUserTurn(
      CLAUDE_AGENT.id,
      "00000000-0000-7000-8000-000000000001",
      "go",
      [],
      "00000000-0000-7000-8000-0000000000d1",
      "2026-05-16T00:00:00Z",
    );
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const button = await screen.findByTestId("agent-compact-button");
    expect(button).not.toBeDisabled();
    await fireEvent.click(button);
    await fireEvent.click(await screen.findByTestId("agent-compact-button"));

    await waitFor(() => expect(compactAgentMock).toHaveBeenCalledTimes(1));
  });
});

describe("compact all button in the sidebar header", () => {
  const T1 = "2026-05-16T00:00:01Z";
  const T2 = "2026-05-16T00:00:02Z";
  const T3 = "2026-05-16T00:00:03Z";

  function claudeAgent(name: string, suffix: string): AgentRecord {
    return { ...CLAUDE_AGENT, id: `00000000-0000-7000-8000-00000000${suffix}`, name };
  }

  /// A live compaction turn in the agent's own list: streaming, finished, or
  /// one that compacted nothing.
  function compactionTurn(
    agent: AgentRecord,
    status: "streaming" | "complete" | "failed" | "cancelled",
    at: string,
  ): Turn {
    return {
      role: "agent",
      turn_id: `turn-compaction-${agent.id}`,
      agent_id: agent.id,
      started_at: at,
      ...(status === "streaming" ? {} : { ended_at: at }),
      status,
      kind: "compaction",
      items: [],
    };
  }

  async function rosterAll(
    state: Awaited<ReturnType<typeof loadState>>,
    agents: AgentRecord[],
  ): Promise<void> {
    for (const agent of agents) await state.registerAgent(agent);
  }

  async function armAndConfirm(): Promise<void> {
    await fireEvent.click(await screen.findByTestId("sidebar-compact-all"));
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "true"),
    );
    await fireEvent.click(screen.getByTestId("sidebar-compact-all"));
  }

  it("is greyed out, and does nothing when clicked, while no agent can be compacted", async () => {
    // A Claude agent that was never sent anything (its history has loaded and
    // is empty) and an Antigravity agent with a conversation: neither can be
    // compacted, so the button must neither arm nor dispatch.
    const state = await loadState();
    await rosterAll(state, [CLAUDE_AGENT, ANTIGRAVITY_AGENT]);
    state.transcripts[ANTIGRAVITY_AGENT.id] = [replyAt(ANTIGRAVITY_AGENT, T1)];
    render(Sidebar, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, ANTIGRAVITY_AGENT] },
    });

    const button = await screen.findByTestId("sidebar-compact-all");
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toHaveAccessibleName("Compact all agents");
    await fireEvent.click(button);
    await fireEvent.click(screen.getByTestId("sidebar-compact-all"));

    expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "false");
    expect(compactAgentMock).not.toHaveBeenCalled();
  });

  it("arms on the first click, naming how many agents it will compact, without dispatching", async () => {
    // The same safety property as the per-agent button, with the count in the
    // armed label: this spends several turns' worth of tokens at once.
    const state = await loadState();
    const second = claudeAgent("claude-two", "ca02");
    await rosterAll(state, [CLAUDE_AGENT, second]);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, T1)];
    state.transcripts[second.id] = [replyAt(second, T1)];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, second] } });

    const button = await screen.findByTestId("sidebar-compact-all");
    expect(button).not.toHaveAttribute("aria-disabled");
    expect(button).toHaveAttribute("data-armed", "false");
    await fireEvent.click(button);

    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "true"),
    );
    expect(screen.getByTestId("sidebar-compact-all")).toHaveAccessibleName("Compact 2 agents now");
    expect(compactAgentMock).not.toHaveBeenCalled();
  });

  it("compacts every eligible agent on the second click, each with its own send id, and skips the rest", async () => {
    // One roster covering the rules: a Claude agent and a Codex agent with
    // conversations are compacted; a Claude agent whose latest action is a
    // finished compaction, a Claude agent never used, and an Antigravity agent
    // are skipped.
    const state = await loadState();
    const codex: AgentRecord = {
      ...CODEX_AGENT,
      session_locator: { codex: { thread_id: "thread-1", partition_date: "2026-05-16" } },
    };
    const compacted = claudeAgent("claude-compacted", "ca03");
    const unused = claudeAgent("claude-unused", "ca04");
    const roster = [CLAUDE_AGENT, codex, compacted, unused, ANTIGRAVITY_AGENT];
    await rosterAll(state, roster);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, T1)];
    state.transcripts[codex.id] = [replyAt(codex, T1)];
    state.transcripts[compacted.id] = [
      replyAt(compacted, T1),
      compactionTurn(compacted, "complete", T2),
    ];
    state.transcripts[ANTIGRAVITY_AGENT.id] = [replyAt(ANTIGRAVITY_AGENT, T1)];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: roster } });

    await fireEvent.click(await screen.findByTestId("sidebar-compact-all"));
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAccessibleName(
        "Compact 2 agents now",
      ),
    );
    await fireEvent.click(screen.getByTestId("sidebar-compact-all"));

    await waitFor(() => expect(compactAgentMock).toHaveBeenCalledTimes(2));
    const calls = compactAgentMock.mock.calls;
    expect(calls.map(([agentId]) => agentId)).toEqual([CLAUDE_AGENT.id, codex.id]);
    // One id per compaction: a compaction is never a fan-out, so nothing
    // groups them, and each queued row needs its own id to cancel with.
    const sendIds = calls.map(([, sendId]) => sendId);
    expect(new Set(sendIds).size).toBe(2);
    for (const sendId of sendIds) expect(sendId).toMatch(/^[0-9a-f-]{36}$/);
    await waitFor(() => {
      for (const agentId of [CLAUDE_AGENT.id, codex.id]) {
        const pending = state.runtimes[agentId]?.pending_sends ?? [];
        expect(pending).toHaveLength(1);
        expect(pending[0]?.kind).toBe("compaction");
      }
    });
    // Disarmed after firing, and with both compactions now queued nothing is
    // left to compact, so a further click can't queue a second round.
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "false"),
    );
    expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("aria-disabled", "true");
  });

  it("skips an agent whose compaction is queued or running, but not one whose compaction failed", async () => {
    // A queued or streaming compaction is the agent's latest action already. A
    // failed one compacted nothing, so that agent is still worth compacting.
    const state = await loadState();
    const queued = claudeAgent("claude-queued", "ca05");
    const running = claudeAgent("claude-running", "ca06");
    const failed = claudeAgent("claude-failed", "ca07");
    await rosterAll(state, [queued, running, failed]);
    state.transcripts[queued.id] = [replyAt(queued, T1)];
    state.runtimes[queued.id] = {
      ...state.runtimes[queued.id]!,
      pending_sends: [
        {
          send_id: "00000000-0000-7000-8000-0000000000e1",
          user_turn_id: "00000000-0000-7000-8000-0000000000e2",
          kind: "compaction",
          queued_at: T2,
        },
      ],
    };
    state.transcripts[running.id] = [
      replyAt(running, T1),
      compactionTurn(running, "streaming", T2),
    ];
    state.transcripts[failed.id] = [replyAt(failed, T1), compactionTurn(failed, "failed", T2)];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [queued, running, failed] } });

    await fireEvent.click(await screen.findByTestId("sidebar-compact-all"));
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAccessibleName("Compact 1 agent now"),
    );
    await fireEvent.click(screen.getByTestId("sidebar-compact-all"));

    await waitFor(() => expect(compactAgentMock).toHaveBeenCalledTimes(1));
    expect(compactAgentMock.mock.calls[0]![0]).toBe(failed.id);
  });

  it("treats a reopened compaction marker newer than the last reply as the agent's latest action", async () => {
    // After a reopen the compaction row is gone and only its marker remains in
    // the project's conversation. One agent's marker is newer than its last
    // reply, so it is skipped; the other has replied since, so it is compacted.
    // The skipped one's marker recorded no size, as a Codex marker from an
    // older file does: the rule is about when it sits, not what it carries.
    const state = await loadState();
    const since = claudeAgent("claude-since", "ca08");
    await rosterAll(state, [CLAUDE_AGENT, since]);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, T1)];
    state.transcripts[since.id] = [replyAt(since, T3)];
    workspaceConversations[PROJECT_ID] = {
      items: [
        compactionMarker(CLAUDE_AGENT, T2, null),
        compactionMarker(since, T2, { tokens: 16_627, window: null }),
      ],
      status: "complete",
    };
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, since] } });

    await fireEvent.click(await screen.findByTestId("sidebar-compact-all"));
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAccessibleName("Compact 1 agent now"),
    );
    await fireEvent.click(screen.getByTestId("sidebar-compact-all"));

    await waitFor(() => expect(compactAgentMock).toHaveBeenCalledTimes(1));
    expect(compactAgentMock.mock.calls[0]![0]).toBe(since.id);
  });

  it("includes a busy agent, whose compaction queues, and a hidden one", async () => {
    // Busy is not a refusal, as on the per-agent button. Hiding is a view
    // setting: a hidden agent still receives sends and still fills its context.
    const state = await loadState();
    const hidden = claudeAgent("claude-hidden", "ca09");
    await rosterAll(state, [CLAUDE_AGENT, hidden]);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, T1)];
    state.transcripts[hidden.id] = [replyAt(hidden, T1)];
    state.dispatchUserTurn(
      CLAUDE_AGENT.id,
      "00000000-0000-7000-8000-000000000001",
      "go",
      [],
      "00000000-0000-7000-8000-0000000000d1",
      T2,
    );
    const panes = await import("$lib/state/transcriptPanes.svelte");
    panes.toggleAgentHidden(PROJECT_ID, [CLAUDE_AGENT.id, hidden.id], hidden.id);
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, hidden] } });

    expect(await screen.findByTestId("sidebar-show-all-agents")).toBeInTheDocument();
    await armAndConfirm();

    await waitFor(() => expect(compactAgentMock).toHaveBeenCalledTimes(2));
    expect(compactAgentMock.mock.calls.map(([agentId]) => agentId)).toEqual([
      CLAUDE_AGENT.id,
      hidden.id,
    ]);
  });

  it("is greyed out while the project's history loads, and becomes active once it has loaded", async () => {
    // The eligibility read is blind until the history is in: no turns and no
    // markers, so every agent would look eligible, and the backend has no
    // reason to refuse a second compaction of an agent compacted just before
    // the restart. Fork waits on the same condition for the same reason.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.runtimes[CLAUDE_AGENT.id] = {
      ...state.runtimes[CLAUDE_AGENT.id]!,
      hydration_status: "loading",
    };
    workspaceConversations[PROJECT_ID] = { items: [], status: "loading" };
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const button = await screen.findByTestId("sidebar-compact-all");
    expect(button).toHaveAttribute("aria-disabled", "true");
    await fireEvent.click(button);
    expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "false");

    state.runtimes[CLAUDE_AGENT.id] = {
      ...state.runtimes[CLAUDE_AGENT.id]!,
      hydration_status: "complete",
    };
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, T1)];
    workspaceConversations[PROJECT_ID] = { items: [], status: "complete" };
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).not.toHaveAttribute("aria-disabled"),
    );
    expect(compactAgentMock).not.toHaveBeenCalled();
  });

  it.each([
    [
      "the project's history failed to load",
      () => {
        workspaceConversations[PROJECT_ID] = {
          items: [],
          status: "failed",
          error: "could not read a session file",
        };
      },
    ],
    [
      "the project's folder is unavailable",
      () => {
        workspaceProjects.list = [
          {
            id: PROJECT_ID,
            name: "gone",
            created_at: T1,
            directory: "/missing",
            directory_available: false,
            last_activity: T1,
            archived: false,
          },
        ];
      },
    ],
  ])("stays greyed out while %s, even with an agent to compact", async (_why, arrange) => {
    // A failed load leaves the same blind read as a load in progress, until a
    // retry succeeds. With the folder gone every compaction would fail at
    // spawn, one failure row per agent.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, T1)];
    arrange();
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const button = await screen.findByTestId("sidebar-compact-all");
    expect(button).toHaveAttribute("aria-disabled", "true");
    await fireEvent.click(button);
    expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "false");
    expect(compactAgentMock).not.toHaveBeenCalled();
  });

  it("skips an agent whose own history failed to load while the rest of the project loaded", async () => {
    // One agent's session file can fail to parse while the project reads as
    // loaded. That agent has no turns and no markers to judge by, so it is
    // skipped rather than compacted blind; its card shows the load error, and
    // its own compact button still works.
    const state = await loadState();
    const unreadable = claudeAgent("claude-unreadable", "ca10");
    await rosterAll(state, [CLAUDE_AGENT, unreadable]);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, T1)];
    state.runtimes[unreadable.id] = {
      ...state.runtimes[unreadable.id]!,
      hydration_status: "failed",
      hydration_error: "could not read the session file",
    };
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, unreadable] } });

    await fireEvent.click(await screen.findByTestId("sidebar-compact-all"));
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAccessibleName("Compact 1 agent now"),
    );
    await fireEvent.click(screen.getByTestId("sidebar-compact-all"));

    await waitFor(() => expect(compactAgentMock).toHaveBeenCalledTimes(1));
    expect(compactAgentMock.mock.calls[0]![0]).toBe(CLAUDE_AGENT.id);
  });

  it("keeps skipping a just-compacted agent when a context breakdown is queued behind it", async () => {
    // A queued breakdown isn't conversation and leaves no row, so it can't be
    // the agent's latest action; the finished compaction before it still is.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      replyAt(CLAUDE_AGENT, T1),
      compactionTurn(CLAUDE_AGENT, "complete", T2),
    ];
    state.runtimes[CLAUDE_AGENT.id] = {
      ...state.runtimes[CLAUDE_AGENT.id]!,
      pending_sends: [
        {
          send_id: "00000000-0000-7000-8000-0000000000e3",
          user_turn_id: "00000000-0000-7000-8000-0000000000e4",
          kind: "context_report",
        },
      ],
    };
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const button = await screen.findByTestId("sidebar-compact-all");
    expect(button).toHaveAttribute("aria-disabled", "true");
  });

  it("ignores a queued compaction already asked to cancel, so the agent can be compacted again", async () => {
    // A cancel-requested entry is about to be dropped, so it isn't the agent's
    // latest action; the reply before it is, and a reply leaves the agent
    // eligible.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, T1)];
    state.runtimes[CLAUDE_AGENT.id] = {
      ...state.runtimes[CLAUDE_AGENT.id]!,
      pending_sends: [
        {
          send_id: "00000000-0000-7000-8000-0000000000e5",
          user_turn_id: "00000000-0000-7000-8000-0000000000e6",
          kind: "compaction",
          queued_at: T2,
          cancel_requested: true,
        },
      ],
    };
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await armAndConfirm();

    await waitFor(() => expect(compactAgentMock).toHaveBeenCalledTimes(1));
    expect(compactAgentMock.mock.calls[0]![0]).toBe(CLAUDE_AGENT.id);
  });

  it("disarms when the button becomes blocked, so unblocking it needs two fresh clicks", async () => {
    // Armed, then the project goes back to loading (a retry after a failed
    // load). Hiding the confirm while blocked is not enough: if the armed flag
    // survived, the confirm would reappear when the load finished and one click
    // would dispatch.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, T1)];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await fireEvent.click(await screen.findByTestId("sidebar-compact-all"));
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "true"),
    );

    workspaceConversations[PROJECT_ID] = { items: [], status: "loading" };
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("aria-disabled", "true"),
    );
    workspaceConversations[PROJECT_ID] = { items: [], status: "complete" };
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).not.toHaveAttribute("aria-disabled"),
    );

    expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "false");
    await fireEvent.click(screen.getByTestId("sidebar-compact-all"));
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "true"),
    );
    expect(compactAgentMock).not.toHaveBeenCalled();
  });

  it.each([
    ["the pointer leaves", (el: HTMLElement) => fireEvent.pointerLeave(el)],
    ["focus moves away", (el: HTMLElement) => fireEvent.blur(el)],
  ])("disarms when %s, so a later click re-arms instead of firing", async (_when, leave) => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [replyAt(CLAUDE_AGENT, T1)];
    render(Sidebar, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await fireEvent.click(await screen.findByTestId("sidebar-compact-all"));
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "true"),
    );
    await leave(screen.getByTestId("sidebar-compact-all"));

    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "false"),
    );
    await fireEvent.click(screen.getByTestId("sidebar-compact-all"));
    await waitFor(() =>
      expect(screen.getByTestId("sidebar-compact-all")).toHaveAttribute("data-armed", "true"),
    );
    expect(compactAgentMock).not.toHaveBeenCalled();
  });
});
