import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { fireEvent, render, screen, within } from "@testing-library/svelte";
import type { AgentRecord, ConversationItem, NormalizedEvent } from "$lib/types";
import { DEFAULT_COMPACTION_LIMIT } from "$lib/compactionLimit";
// Static import so the component-tree transform happens at module collection,
// not inside the first test's timeout (cold CI transforms have no vite cache).
// `vi.mock` is hoisted above imports, so the mocks below still apply.
import TranscriptPanes from "./TranscriptPanes.svelte";
import {
  createEmptyPane,
  layoutFor,
  maximizePane,
  minimizePane,
  moveAgentToPane,
  moveAgentToNewPane,
  toggleAgentHidden,
  unassignAgentFromPane,
  _testing as panesState,
} from "$lib/state/transcriptPanes.svelte";
import {
  selectionFor,
  setRecipients,
  _testing as selectionState,
} from "$lib/state/recipientSelection.svelte";
import { setProjectCompact, _testing as previewState } from "$lib/state/transcriptPreview.svelte";
import { workflowRuns, _testing as workflowState } from "$lib/state/workflows.svelte";
import {
  addHeldForward,
  removeHeldForward,
  _testing as heldForwardsState,
} from "$lib/state/heldForwards.svelte";
import {
  beginOperation,
  finishOperation,
  _testing as composeOperationsState,
} from "$lib/state/composeOperations.svelte";
import { tick } from "svelte";

const listeners = new Map<string, (e: { payload: NormalizedEvent }) => void>();
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, cb: (e: { payload: NormalizedEvent }) => void) => {
    listeners.set(name, cb);
    return vi.fn();
  }),
}));

const invokeMock = vi.fn(
  async (_cmd: string, _args?: Record<string, unknown>): Promise<unknown> => null,
);
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => invokeMock(cmd, args),
  convertFileSrc: (path: string) => `asset://localhost/${path}`,
}));

const copyTextMock = vi.fn(async (_t: string): Promise<void> => undefined);
vi.mock("$lib/native", () => ({
  copyText: (t: string) => copyTextMock(t),
}));

async function loadState() {
  return await import("$lib/state/index.svelte");
}

const PROJECT_ID = "00000000-0000-7000-8000-0000000000ff";

const ALICE: AgentRecord = {
  id: "00000000-0000-7000-8000-000000000aaa",
  project_id: PROJECT_ID,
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
const BOB: AgentRecord = {
  id: "00000000-0000-7000-8000-000000000bbb",
  project_id: PROJECT_ID,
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
const ROSTER = [ALICE, BOB];
const ROSTER_IDS = [ALICE.id, BOB.id];

function numberedAgent(index: number): AgentRecord {
  const harness = index % 2 === 0 ? "codex" : "claude_code";
  return {
    id: `00000000-0000-7000-8000-${String(index).padStart(12, "0")}`,
    project_id: PROJECT_ID,
    name: `agent-${index}`,
    harness,
    session_locator: null,
    model: null,
    effort: null,
    model_choices: [],
    effort_choices: [],
    compaction_limit: DEFAULT_COMPACTION_LIMIT[harness],
    created_at: `2026-05-16T00:00:${String(index).padStart(2, "0")}Z`,
  };
}

async function seedTwoAgentTranscripts(): Promise<void> {
  const state = await loadState();
  await state.registerAgent(ALICE);
  await state.registerAgent(BOB);
  state.transcripts[ALICE.id] = [
    {
      role: "user",
      turn_id: "user-1",
      agent_id: ALICE.id,
      started_at: "2026-05-16T00:00:00Z",
      text: "hi alice",
    },
    {
      role: "agent",
      turn_id: "agent-1",
      agent_id: ALICE.id,
      started_at: "2026-05-16T00:00:01Z",
      status: "complete",
      items: [{ item_kind: "text", kind: "text", text: "hello from alice" }],
    },
  ];
  state.transcripts[BOB.id] = [
    {
      role: "user",
      turn_id: "user-2",
      agent_id: BOB.id,
      started_at: "2026-05-16T00:00:02Z",
      text: "hi bob",
    },
    {
      role: "agent",
      turn_id: "agent-2",
      agent_id: BOB.id,
      started_at: "2026-05-16T00:00:03Z",
      status: "complete",
      items: [{ item_kind: "text", kind: "text", text: "hello from bob" }],
    },
  ];
}

const focusSpy = vi.fn();

function renderPanes(overlay: ConversationItem[] = []) {
  return render(TranscriptPanes, {
    props: { projectId: PROJECT_ID, agents: ROSTER, overlay, onRequestComposeFocus: focusSpy },
  });
}

function paneEls(): HTMLElement[] {
  return screen.getAllByTestId("transcript-pane");
}

beforeEach(() => {
  // Module-global pane/selection state resets up front (not in afterEach):
  // vitest afterEach hooks run LIFO, before testing-library's auto-cleanup
  // unmounts the previous test's component — resetting under a live component
  // lets its effects observe (and react to) the wipe.
  panesState.reset();
  selectionState.reset();
  workflowState.reset();
  heldForwardsState.reset();
  composeOperationsState.reset();
  focusSpy.mockReset();
  listeners.clear();
  invokeMock.mockReset();
  setProjectCompact(PROJECT_ID, false);
});

afterEach(async () => {
  const { _testing } = await loadState();
  _testing.reset();
  previewState.reset();
});

describe("single pane (the no-split default)", () => {
  it("renders one pane with no chrome: no header, no gutter, no coverage, no overlay", async () => {
    await seedTwoAgentTranscripts();
    renderPanes();

    expect(paneEls()).toHaveLength(1);
    expect(screen.queryByTestId("pane-header")).not.toBeInTheDocument();
    expect(screen.queryByTestId("pane-gutter-1")).not.toBeInTheDocument();
    expect(paneEls()[0]).not.toHaveAttribute("data-coverage");
    expect(screen.queryByTestId("pane-coverage")).not.toBeInTheDocument();

    // Targeting chrome is inert with one pane: holding Cmd shows no overlay.
    await fireEvent.pointerEnter(paneEls()[0]!);
    await fireEvent.keyDown(window, { key: "Meta" });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    // Cmd+click does not re-target either.
    setRecipients(PROJECT_ID, [ALICE.id]);
    await fireEvent.click(paneEls()[0]!, { metaKey: true });
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("shows the full merged transcript", async () => {
    await seedTwoAgentTranscripts();
    renderPanes();
    const turns = screen.getAllByTestId("turn");
    expect(turns).toHaveLength(4);
  });
});

describe("visibility filtering in the single default pane", () => {
  it("hiding an agent removes its turns and sole-recipient messages; mixed-recipient messages survive", async () => {
    await seedTwoAgentTranscripts();
    const overlay: ConversationItem[] = [
      {
        kind: "user_message",
        id: "send-both",
        send_id: "send-both",
        agent_ids: [ALICE.id, BOB.id],
        text: "to both agents",
        at: "2026-05-16T00:00:04Z",
      },
    ];
    toggleAgentHidden(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes(overlay);

    // Bob's turns and his sole-recipient prompt are gone...
    expect(screen.queryByText("hello from bob")).not.toBeInTheDocument();
    expect(screen.queryByText("hi bob")).not.toBeInTheDocument();
    // ...alice's remain, and the mixed-recipient message survives (pruned to
    // its surviving recipient).
    expect(screen.getByText("hello from alice")).toBeInTheDocument();
    expect(screen.getByText("to both agents")).toBeInTheDocument();
  });
});

describe("per-pane content (partition)", () => {
  it("preserves long user and assistant Markdown when a reply grows while another pane is open", async (): Promise<void> => {
    await seedTwoAgentTranscripts();
    const state = await loadState();
    state.transcripts[ALICE.id] = [
      {
        role: "user",
        turn_id: "long-user",
        agent_id: ALICE.id,
        started_at: "2026-05-16T00:00:00Z",
        text: "**User message**\n\n" + "prose ".repeat(10_000) + "\n\n**User tail**",
      },
    ];
    const bobPaneId = moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    const alicePaneId = layoutFor(PROJECT_ID, ROSTER_IDS).panes[0]!.id;
    maximizePane(PROJECT_ID, ROSTER_IDS, alicePaneId);
    const { container } = renderPanes();
    const listener = listeners.get(`agent:${ALICE.id}`);
    if (!listener) throw new Error("expected Alice's event listener");
    const text = "**M3: Read and sync.**\n\n" + "prose ".repeat(8_000);
    listener({
      payload: {
        type: "turn_start",
        turn_id: "long-reply",
        message_id: "long-message",
        send_id: "long-send",
        started_at: "2026-05-16T00:00:01Z",
      },
    });
    listener({ payload: { type: "content_chunk", turn_id: "long-reply", kind: "text", text } });
    await tick();
    expect(screen.getByText("M3: Read and sync.", { selector: "strong" })).toBeInTheDocument();

    maximizePane(PROJECT_ID, ROSTER_IDS, bobPaneId);
    await tick();
    expect(
      screen.queryByText("M3: Read and sync.", { selector: "strong" }),
    ).not.toBeInTheDocument();
    listener({
      payload: {
        type: "content_chunk",
        turn_id: "long-reply",
        kind: "text",
        text: "\n\n" + "more prose ".repeat(1_000) + "\n\n**Assistant tail**",
      },
    });
    maximizePane(PROJECT_ID, ROSTER_IDS, alicePaneId);
    await tick();
    expect(screen.getByText("M3: Read and sync.", { selector: "strong" })).toBeInTheDocument();
    expect(screen.getByText("Assistant tail", { selector: "strong" })).toBeInTheDocument();
    expect(container.querySelector('[data-role="user"] strong')?.textContent).toBe("User message");
    expect(screen.getByText("User tail", { selector: "strong" })).toBeInTheDocument();

    listener({
      payload: {
        type: "turn_end",
        turn_id: "long-reply",
        outcome: { status: "completed" },
        ended_at: "2026-05-16T00:00:04Z",
      },
    });
    await tick();
    expect(screen.getByText("Assistant tail", { selector: "strong" })).toBeInTheDocument();
    expect(screen.queryByTestId("turn-working")).not.toBeInTheDocument();
  });

  it("each pane shows only its agents' turns and their user messages", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    const [paneA, paneB] = paneEls();
    expect(paneEls()).toHaveLength(2);

    expect(within(paneA!).getByText("hi alice")).toBeInTheDocument();
    expect(within(paneA!).getByText("hello from alice")).toBeInTheDocument();
    expect(within(paneA!).queryByText("hi bob")).not.toBeInTheDocument();
    expect(within(paneA!).queryByText("hello from bob")).not.toBeInTheDocument();

    expect(within(paneB!).getByText("hi bob")).toBeInTheDocument();
    expect(within(paneB!).getByText("hello from bob")).toBeInTheDocument();
    expect(within(paneB!).queryByText("hi alice")).not.toBeInTheDocument();
  });

  it("a historical user message renders only in panes hosting a recipient", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    const overlay: ConversationItem[] = [
      {
        kind: "user_message",
        id: "send-bob-only",
        send_id: "send-bob-only",
        agent_ids: [BOB.id],
        text: "for bob's eyes",
        at: "2026-05-16T00:00:04Z",
      },
    ];
    renderPanes(overlay);

    const [paneA, paneB] = paneEls();
    expect(within(paneB!).getByText("for bob's eyes")).toBeInTheDocument();
    expect(within(paneA!).queryByText("for bob's eyes")).not.toBeInTheDocument();
  });

  it("a fan-out spanning panes renders the user message in each pane, single-recipient style", async () => {
    const state = await loadState();
    await state.registerAgent(ALICE);
    await state.registerAgent(BOB);
    const sendId = "00000000-0000-7000-8000-0000000000d1";
    state.transcripts[ALICE.id] = [
      {
        role: "user",
        turn_id: "user-1",
        agent_id: ALICE.id,
        send_id: sendId,
        started_at: "2026-05-16T00:00:00Z",
        text: "both of you",
      },
    ];
    state.transcripts[BOB.id] = [
      {
        role: "user",
        turn_id: "user-2",
        agent_id: BOB.id,
        send_id: sendId,
        started_at: "2026-05-16T00:00:00Z",
        text: "both of you",
      },
    ];
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    // Each pane's roster is one recipient, so buildUnifiedRows collapses the
    // fan-out to a plain single-recipient send per pane — message once per
    // pane, no fan-out columns.
    const [paneA, paneB] = paneEls();
    expect(within(paneA!).getAllByText("both of you")).toHaveLength(1);
    expect(within(paneB!).getAllByText("both of you")).toHaveLength(1);
    expect(screen.queryByTestId("fanout-group")).not.toBeInTheDocument();
  });
});

describe("pane chrome (headers, rename, close)", () => {
  it("renders headers with pane names once split", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();
    const names = screen.getAllByTestId("pane-name").map((el) => el.textContent?.trim());
    expect(names).toEqual(["Pane 1", "Pane 2"]);
    const chips = screen.getAllByTestId("pane-member-chip").map((el) => el.textContent?.trim());
    expect(chips).toEqual(["alice", "bob"]);
  });

  it("swaps a member chip's harness icon for a spinner only while that member works, hidden or not", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    toggleAgentHidden(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();
    const chip = (): HTMLElement => within(paneEls()[1]!).getByTestId("pane-member-chip");
    expect(within(chip()).queryByTestId("pane-member-working")).toBeNull();

    const state = await loadState();
    state.runtimes[BOB.id] = { ...state.runtimes[BOB.id]!, run_status: "processing" };
    await tick();
    expect(within(chip()).getByTestId("pane-member-working")).toBeInTheDocument();
    expect(chip()).toHaveTextContent(/^bob\s*, working$/);
    expect(
      within(within(paneEls()[0]!).getByTestId("pane-member-chip")).queryByTestId(
        "pane-member-working",
      ),
    ).toBeNull();

    state.runtimes[BOB.id] = { ...state.runtimes[BOB.id]!, run_status: "idle" };
    await tick();
    expect(within(chip()).queryByTestId("pane-member-working")).toBeNull();
  });

  it("swaps a waiting member chip's harness icon for a still clock until the wait ends", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();
    const chip = (): HTMLElement => within(paneEls()[1]!).getByTestId("pane-member-chip");
    const state = await loadState();
    state.runtimes[ALICE.id] = { ...state.runtimes[ALICE.id]!, run_status: "processing" };
    addHeldForward(PROJECT_ID, {
      forwardId: "f1",
      sendId: "send-f",
      body: "",
      sources: [{ id: ALICE.id, name: ALICE.name }],
      recipients: [BOB.id],
    });
    await tick();
    const clock = within(chip()).getByTestId("pane-member-waiting");
    expect(clock.tagName.toLowerCase()).toBe("svg");
    expect(clock).toHaveAttribute("width", "12");
    expect(clock).toHaveClass("text-muted");
    expect(within(chip()).queryByTestId("pane-member-working")).toBeNull();
    expect(chip()).toHaveTextContent(/^bob\s*, waiting$/);

    removeHeldForward(PROJECT_ID, "f1");
    await tick();
    expect(within(chip()).queryByTestId("pane-member-waiting")).toBeNull();
    expect(chip()).toHaveTextContent(/^bob$/);
  });

  it("renames via the explicit edit affordance without re-targeting", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, []);
    renderPanes();

    await fireEvent.click(screen.getAllByTestId("pane-actions")[0]!);
    await fireEvent.click(screen.getByTestId("pane-rename"));
    const input = screen.getByTestId("pane-rename-input");
    await fireEvent.input(input, { target: { value: "reviewers" } });
    await fireEvent.keyDown(input, { key: "Enter" });

    expect(screen.getAllByTestId("pane-name")[0]).toHaveTextContent("reviewers");
    // Entering rename mode / committing never touched the recipient set.
    expect(selectionFor(PROJECT_ID)).toEqual([]);
  });

  it("renames by double-clicking the pane name while a single click stays inert", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [ALICE.id]);
    renderPanes();

    const name = screen.getAllByTestId("pane-name")[1]!;
    await fireEvent.click(name);
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
    expect(screen.queryByTestId("pane-rename-input")).not.toBeInTheDocument();

    await fireEvent.dblClick(name);
    const input = screen.getByTestId("pane-rename-input");
    expect(input).toHaveValue("Pane 2");
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);

    await fireEvent.input(input, { target: { value: "reviewers" } });
    await fireEvent.keyDown(input, { key: "Enter" });
    expect(screen.getAllByTestId("pane-name")[1]).toHaveTextContent("reviewers");
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);

    await fireEvent.click(screen.getAllByTestId("pane-name")[1]!, { metaKey: true });
    expect(selectionFor(PROJECT_ID)).toEqual([BOB.id]);
  });

  it("closing one of two panes dismisses that pane's agents, leaving the survivor", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    await fireEvent.click(screen.getAllByTestId("pane-actions")[1]!);
    await fireEvent.click(screen.getByTestId("pane-close"));

    expect(paneEls()).toHaveLength(1);
    const layout = layoutFor(PROJECT_ID, ROSTER_IDS);
    // Bob is dismissed: unassigned (invisible), only Alice remains. Chrome stays
    // so the set-aside agent can be brought back via "Return to unified view".
    expect(layout.panes[0]!.members).toEqual([ALICE.id]);
    expect(within(paneEls()[0]!).getByText("hello from alice")).toBeInTheDocument();
    expect(within(paneEls()[0]!).queryByText("hello from bob")).not.toBeInTheDocument();
    expect(screen.getByTestId("pane-header")).toBeInTheDocument();
  });

  it("closing one of two panes drops the dismissed agent and targets the survivor", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id); // pane 1: alice, pane 2: bob
    setRecipients(PROJECT_ID, [BOB.id]);
    renderPanes();

    // Close Bob's pane → Bob is dismissed (deselected) and the lone survivor
    // (Alice) is targeted.
    await fireEvent.click(screen.getAllByTestId("pane-actions")[1]!);
    await fireEvent.click(screen.getByTestId("pane-close"));

    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("returns to the unified view from a two-pane split, preserving selection", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [BOB.id]);
    renderPanes();

    await fireEvent.click(screen.getAllByTestId("pane-actions")[0]!);
    await fireEvent.click(screen.getByTestId("pane-return-unified"));

    const layout = layoutFor(PROJECT_ID, ROSTER_IDS);
    expect(layout.panes).toHaveLength(1);
    expect(layout.panes[0]!.members).toEqual([ALICE.id, BOB.id]);
    // Un-dismissing everyone doesn't retarget — selection is preserved.
    expect(selectionFor(PROJECT_ID)).toEqual([BOB.id]);
  });

  it("closing one of three panes unassigns and deselects that pane's agent", async () => {
    const carol = numberedAgent(3);
    const agents = [ALICE, BOB, carol];
    const rosterIds = agents.map((a) => a.id);
    moveAgentToNewPane(PROJECT_ID, rosterIds, BOB.id); // pane 2: bob
    moveAgentToNewPane(PROJECT_ID, rosterIds, carol.id); // pane 3: carol
    setRecipients(PROJECT_ID, [ALICE.id, BOB.id, carol.id]);
    render(TranscriptPanes, { props: { projectId: PROJECT_ID, agents } });

    // With 3 panes, closing one stays a split: Bob is unassigned + deselected,
    // not merged back.
    await fireEvent.click(screen.getAllByTestId("pane-actions")[1]!);
    await fireEvent.click(screen.getByTestId("pane-close"));

    const layout = layoutFor(PROJECT_ID, rosterIds);
    expect(layout.panes).toHaveLength(2);
    expect(layout.panes.flatMap((p) => p.members)).not.toContain(BOB.id);
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id, carol.id]);
  });

  it("closing a pane targets the sole visible survivor, ignoring an already-minimized sibling", async () => {
    const carol = numberedAgent(3);
    const agents = [ALICE, BOB, carol];
    const rosterIds = agents.map((a) => a.id);
    moveAgentToNewPane(PROJECT_ID, rosterIds, BOB.id); // pane 2: bob
    const carolPaneId = moveAgentToNewPane(PROJECT_ID, rosterIds, carol.id); // pane 3: carol
    minimizePane(PROJECT_ID, rosterIds, carolPaneId);
    setRecipients(PROJECT_ID, [ALICE.id, BOB.id, carol.id]);
    render(TranscriptPanes, { props: { projectId: PROJECT_ID, agents } });

    // Only pane 1 (alice) and pane 2 (bob) are visible; pane 3 (carol) is
    // minimized. Closing bob's pane leaves exactly one *visible* pane, so
    // alice is targeted — carol drops out of the selection even though her
    // pane wasn't touched, because targeting replaces the whole set.
    await fireEvent.click(screen.getAllByTestId("pane-actions")[1]!);
    await fireEvent.click(screen.getByTestId("pane-close"));

    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("closing a pane leaves selection untouched when the sole visible survivor is empty", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id); // pane 1: alice, pane 2: bob
    unassignAgentFromPane(PROJECT_ID, ROSTER_IDS, ALICE.id); // pane 1 now empty
    setRecipients(PROJECT_ID, [ALICE.id, BOB.id]);
    renderPanes();

    // The sole visible survivor (pane 1) is empty — targeting it would silently
    // clear the selection, so bob is deselected directly instead and alice's
    // (unrelated) selection survives.
    await fireEvent.click(screen.getAllByTestId("pane-actions")[1]!);
    await fireEvent.click(screen.getByTestId("pane-close"));

    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("closing a pane is refused while a send is rendering", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [BOB.id]);
    renderPanes();

    const opId = beginOperation(PROJECT_ID, { kind: "prompt_send" })!;
    await fireEvent.click(screen.getAllByTestId("pane-actions")[1]!);
    await fireEvent.click(screen.getByTestId("pane-close"));

    expect(paneEls()).toHaveLength(2);
    expect(layoutFor(PROJECT_ID, ROSTER_IDS).panes).toHaveLength(2);
    expect(selectionFor(PROJECT_ID)).toEqual([BOB.id]);
    finishOperation(PROJECT_ID, opId);
  });

  it("returns to the unified view from a multi-pane split, preserving selection", async () => {
    const carol = numberedAgent(3);
    const agents = [ALICE, BOB, carol];
    const rosterIds = agents.map((a) => a.id);
    moveAgentToNewPane(PROJECT_ID, rosterIds, BOB.id);
    moveAgentToNewPane(PROJECT_ID, rosterIds, carol.id); // 3 panes
    setRecipients(PROJECT_ID, [BOB.id]);
    render(TranscriptPanes, { props: { projectId: PROJECT_ID, agents } });

    await fireEvent.click(screen.getAllByTestId("pane-actions")[0]!);
    await fireEvent.click(screen.getByTestId("pane-return-unified"));

    const layout = layoutFor(PROJECT_ID, rosterIds);
    expect(layout.panes).toHaveLength(1);
    expect(layout.panes[0]!.members).toEqual(rosterIds);
    // Exiting the split keeps whatever was selected — no retargeting.
    expect(selectionFor(PROJECT_ID)).toEqual([BOB.id]);
  });

  it("returns to the unified view from a single pane holding orphaned agents", async () => {
    await seedTwoAgentTranscripts();
    // A single pane that doesn't hold the whole roster (e.g. a newly added agent
    // lands unassigned): Bob is orphaned and invisible, with chrome shown.
    unassignAgentFromPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [ALICE.id]);
    renderPanes();

    await fireEvent.click(screen.getByTestId("pane-actions"));
    await fireEvent.click(screen.getByTestId("pane-return-unified"));

    const layout = layoutFor(PROJECT_ID, ROSTER_IDS);
    expect(layout.panes).toHaveLength(1);
    expect(layout.panes[0]!.members).toEqual([ALICE.id, BOB.id]); // Bob re-merged, visible
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]); // selection preserved
  });

  it("removing a pane member chip unassigns that agent", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    const paneB = paneEls()[1]!;
    await fireEvent.click(within(paneB).getByTestId("pane-member-remove"));

    const layout = layoutFor(PROJECT_ID, ROSTER_IDS);
    expect(layout.panes[1]!.members).toEqual([]);
    expect(within(paneB).queryByText("hello from bob")).not.toBeInTheDocument();
    expect(within(paneB).getByTestId("pane-empty")).toHaveTextContent(/this pane is empty/i);
    expect(within(paneB).getByTestId("pane-empty")).toHaveTextContent(/add an agent from the/i);
  });

  it("the pane actions menu adds an unassigned agent", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    const paneB = paneEls()[1]!;
    await fireEvent.click(within(paneB).getByTestId("pane-member-remove"));
    await fireEvent.click(within(paneB).getByTestId("pane-actions"));
    await fireEvent.click(screen.getByTestId(`pane-add-agent-${BOB.id}`));

    expect(layoutFor(PROJECT_ID, ROSTER_IDS).panes[1]!.members).toEqual([BOB.id]);
    expect(within(paneEls()[1]!).getByText("hello from bob")).toBeInTheDocument();
  });

  it("the pane actions menu moves an agent from another pane", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    const paneB = paneEls()[1]!;
    await fireEvent.click(within(paneB).getByTestId("pane-actions"));
    await fireEvent.click(screen.getByTestId(`pane-add-agent-${ALICE.id}`));

    const layout = layoutFor(PROJECT_ID, ROSTER_IDS);
    expect(layout.panes[0]!.members).toEqual([]);
    expect(layout.panes[1]!.members).toEqual([BOB.id, ALICE.id]);
    expect(within(paneEls()[0]!).queryByText("hello from alice")).not.toBeInTheDocument();
    expect(within(paneEls()[1]!).getByText("hello from alice")).toBeInTheDocument();
  });

  it("removing a pane member chip deselects that agent's compose chip", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [ALICE.id, BOB.id]);
    renderPanes();

    await fireEvent.click(within(paneEls()[1]!).getByTestId("pane-member-remove"));

    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("moving an agent into a pane from the actions menu selects its compose chip", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, []);
    renderPanes();

    const paneB = paneEls()[1]!;
    await fireEvent.click(within(paneB).getByTestId("pane-actions"));
    await fireEvent.click(screen.getByTestId(`pane-add-agent-${ALICE.id}`));

    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("removing a pane member chip is refused while a send is rendering", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [ALICE.id, BOB.id]);
    renderPanes();

    const opId = beginOperation(PROJECT_ID, { kind: "prompt_send" })!;
    await fireEvent.click(within(paneEls()[1]!).getByTestId("pane-member-remove"));

    expect(layoutFor(PROJECT_ID, ROSTER_IDS).panes[1]!.members).toEqual([BOB.id]);
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id, BOB.id]);
    finishOperation(PROJECT_ID, opId);
  });

  it("adding an agent to a pane from the actions menu is refused while a send is rendering", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, []);
    renderPanes();

    const opId = beginOperation(PROJECT_ID, { kind: "prompt_send" })!;
    const paneB = paneEls()[1]!;
    await fireEvent.click(within(paneB).getByTestId("pane-actions"));
    await fireEvent.click(screen.getByTestId(`pane-add-agent-${ALICE.id}`));

    expect(layoutFor(PROJECT_ID, ROSTER_IDS).panes[1]!.members).toEqual([BOB.id]);
    expect(selectionFor(PROJECT_ID)).toEqual([]);
    finishOperation(PROJECT_ID, opId);
  });

  it("minimizes a pane without changing membership", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, ALICE.id);
    renderPanes();

    await fireEvent.click(screen.getAllByTestId("pane-minimize")[1]!);

    expect(paneEls()).toHaveLength(2);
    expect(layoutFor(PROJECT_ID, ROSTER_IDS).minimized).toEqual([
      layoutFor(PROJECT_ID, ROSTER_IDS).panes[1]!.id,
    ]);
    expect(screen.queryByText("hello from bob")).not.toBeInTheDocument();
  });

  it("minimizing a pane deselects its members when other panes stay visible", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    createEmptyPane(PROJECT_ID, ROSTER_IDS);
    setRecipients(PROJECT_ID, [ALICE.id, BOB.id]);
    renderPanes();

    await fireEvent.click(screen.getAllByTestId("pane-minimize")[1]!);

    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("minimizing a pane selects the sole remaining visible pane", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    const emptyPaneId = createEmptyPane(PROJECT_ID, ROSTER_IDS);
    minimizePane(PROJECT_ID, ROSTER_IDS, emptyPaneId);
    setRecipients(PROJECT_ID, [BOB.id]);
    renderPanes();

    expect(paneEls()).toHaveLength(2);
    await fireEvent.click(screen.getAllByTestId("pane-minimize")[1]!);

    expect(paneEls()).toHaveLength(1);
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("minimizing a pane leaves selection untouched when the sole remaining visible pane is empty", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id); // pane 1: alice, pane 2: bob
    unassignAgentFromPane(PROJECT_ID, ROSTER_IDS, ALICE.id); // pane 1 now empty
    const thirdPaneId = createEmptyPane(PROJECT_ID, ROSTER_IDS); // pane 3, already minimized
    minimizePane(PROJECT_ID, ROSTER_IDS, thirdPaneId);
    setRecipients(PROJECT_ID, [ALICE.id, BOB.id]);
    renderPanes();

    // Visible panes are pane 1 (empty) and pane 2 (bob). Minimizing pane 2
    // would leave the empty pane 1 as the sole survivor — targeting it would
    // silently clear the selection, so bob is deselected directly instead and
    // alice's (unrelated, unassigned) selection survives.
    await fireEvent.click(screen.getAllByTestId("pane-minimize")[1]!);

    expect(paneEls()).toHaveLength(1);
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("minimizing a pane is refused while a send is rendering", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, ALICE.id);
    setRecipients(PROJECT_ID, [BOB.id]);
    renderPanes();

    const opId = beginOperation(PROJECT_ID, { kind: "prompt_send" })!;
    await fireEvent.click(screen.getAllByTestId("pane-minimize")[1]!);

    expect(paneEls()).toHaveLength(3);
    expect(layoutFor(PROJECT_ID, ROSTER_IDS).minimized).toEqual([]);
    expect(selectionFor(PROJECT_ID)).toEqual([BOB.id]);
    finishOperation(PROJECT_ID, opId);
  });

  it("minimizing a pane resolves the sole visible survivor from live layout, not the click-time snapshot", async () => {
    const carol = numberedAgent(3);
    const agents = [ALICE, BOB, carol];
    const rosterIds = agents.map((a) => a.id);
    moveAgentToNewPane(PROJECT_ID, rosterIds, BOB.id); // pane 2: bob
    const carolPaneId = moveAgentToNewPane(PROJECT_ID, rosterIds, carol.id); // pane 3: carol
    setRecipients(PROJECT_ID, [BOB.id, carol.id]);

    let deferredAction: (() => void) | null = null;
    render(TranscriptPanes, {
      props: {
        projectId: PROJECT_ID,
        agents,
        runWithBusy: (action: () => void) => {
          deferredAction = action;
        },
      },
    });

    // Minimize bob's pane, but the host holds the mutation behind the busy
    // spinner (as `App.withTranscriptBusy` really does for two animation
    // frames) instead of running it immediately.
    await fireEvent.click(screen.getAllByTestId("pane-minimize")[1]!);
    expect(deferredAction).not.toBeNull();

    // A same-project gesture (e.g. pane cycling) lands while the minimize is
    // still pending: carol's pane gets minimized independently.
    minimizePane(PROJECT_ID, rosterIds, carolPaneId);

    deferredAction!();

    // At click time two panes (alice, carol) would have remained visible —
    // the stale-snapshot bug would only deselect bob. By the time this ran,
    // carol's pane was already minimized too, so alice is the sole visible
    // survivor and gets targeted instead.
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("shows only maximize controls for exactly two panes", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    expect(paneEls()).toHaveLength(2);
    expect(screen.getAllByTestId("pane-maximize")).toHaveLength(2);
    expect(screen.queryByTestId("pane-minimize")).not.toBeInTheDocument();
  });

  it("maximizes one pane and restores it from its header control", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [ALICE.id]);
    renderPanes();

    await fireEvent.click(screen.getAllByTestId("pane-maximize")[1]!);

    expect(paneEls()).toHaveLength(1);
    expect(paneEls()[0]).toHaveAttribute("data-maximized", "true");
    expect(selectionFor(PROJECT_ID)).toEqual([BOB.id]);
    expect(screen.getByText("hello from bob")).toBeInTheDocument();
    expect(screen.queryByText("hello from alice")).not.toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("pane-maximize"));
    expect(paneEls()).toHaveLength(2);
    expect(screen.getByText("hello from alice")).toBeInTheDocument();
    expect(screen.getByText("hello from bob")).toBeInTheDocument();
  });

  it("maximizing a pane is refused while a send is rendering", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [ALICE.id]);
    renderPanes();

    const opId = beginOperation(PROJECT_ID, { kind: "prompt_send" })!;
    await fireEvent.click(screen.getAllByTestId("pane-maximize")[1]!);

    expect(paneEls()).toHaveLength(2);
    expect(layoutFor(PROJECT_ID, ROSTER_IDS).maximized).toBeNull();
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
    finishOperation(PROJECT_ID, opId);
  });

  it("maximizing a pane targets live membership, not the click-time snapshot", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id); // pane 1: alice, pane 2: bob
    setRecipients(PROJECT_ID, []);

    let deferredAction: (() => void) | null = null;
    render(TranscriptPanes, {
      props: {
        projectId: PROJECT_ID,
        agents: ROSTER,
        runWithBusy: (action: () => void) => {
          deferredAction = action;
        },
      },
    });

    await fireEvent.click(screen.getAllByTestId("pane-maximize")[1]!); // pane 2: bob
    expect(deferredAction).not.toBeNull();

    // A same-project gesture removes bob from the pane while the maximize is
    // still pending behind the busy spinner.
    unassignAgentFromPane(PROJECT_ID, ROSTER_IDS, BOB.id);

    deferredAction!();

    // The stale click-time snapshot still said "bob"; live membership at
    // execution time is empty, so nothing is targeted — bob must not be
    // selected for a pane he's no longer in.
    expect(selectionFor(PROJECT_ID)).toEqual([]);
    expect(layoutFor(PROJECT_ID, ROSTER_IDS).maximized).not.toBeNull();
  });

  it("restoring a maximized pane checks live state, not the click-time snapshot", async () => {
    await seedTwoAgentTranscripts();
    const bobPaneId = moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id); // pane 1: alice, pane 2: bob
    const alicePaneId = layoutFor(PROJECT_ID, ROSTER_IDS).panes[0]!.id;
    maximizePane(PROJECT_ID, ROSTER_IDS, alicePaneId);

    let deferredAction: (() => void) | null = null;
    render(TranscriptPanes, {
      props: {
        projectId: PROJECT_ID,
        agents: ROSTER,
        runWithBusy: (action: () => void) => {
          deferredAction = action;
        },
      },
    });

    // Alice's pane is maximized, so its header control renders as "Restore
    // panes". Click it — the restore is queued behind the busy spinner.
    await fireEvent.click(screen.getByTestId("pane-maximize"));
    expect(deferredAction).not.toBeNull();

    // A same-project gesture (e.g. cycling) maximizes bob's pane instead
    // while the restore is still pending.
    maximizePane(PROJECT_ID, ROSTER_IDS, bobPaneId);

    deferredAction!();

    // The stale click-time intent was "restore alice's maximize"; live state
    // at execution time has bob maximized instead, so the newer maximize
    // survives rather than being silently cleared.
    expect(layoutFor(PROJECT_ID, ROSTER_IDS).maximized).toBe(bobPaneId);
  });

  it("keeps the maximize tooltip quiet until a full-delay re-entry", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();
    const maximize = screen.getAllByTestId("pane-maximize")[1]!;

    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await fireEvent.pointerEnter(maximize);
      await vi.advanceTimersByTimeAsync(700);
      expect(screen.getByTestId("tooltip-content")).toHaveTextContent("Maximize Pane 2");

      await fireEvent.click(maximize);
      const restore = screen.getByTestId("pane-maximize");
      await fireEvent.pointerLeave(restore);
      await fireEvent.pointerEnter(restore);
      await vi.advanceTimersByTimeAsync(300);
      expect(screen.queryByTestId("tooltip-content")).not.toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows pane activity in headers", async () => {
    await seedTwoAgentTranscripts();
    const state = await loadState();
    const runtime = state.runtimes[BOB.id];
    if (runtime === undefined) throw new Error("runtime missing");
    state.runtimes[BOB.id] = {
      ...runtime,
      run_status: "starting",
      pending_sends: [{ send_id: "send-bob", user_turn_id: "user-bob" }],
    };
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    expect(within(paneEls()[1]!).getByTestId("pane-activity")).toBeInTheDocument();
    expect(within(paneEls()[0]!).queryByTestId("pane-activity")).not.toBeInTheDocument();
  });
});

describe("visibility", () => {
  it("an all-hidden pane's Show all reveals only that pane", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    toggleAgentHidden(PROJECT_ID, ROSTER_IDS, BOB.id);
    // alice deliberately hidden in pane 1 — pane 2's reset must not undo it.
    toggleAgentHidden(PROJECT_ID, ROSTER_IDS, ALICE.id);
    renderPanes();

    const paneB = paneEls()[1]!;
    expect(within(paneB).getByTestId("pane-empty")).toHaveTextContent(/all agents .* hidden/i);
    await fireEvent.click(within(paneB).getByTestId("pane-show-all"));

    expect(within(paneEls()[1]!).getByText("hello from bob")).toBeInTheDocument();
    expect(within(paneEls()[0]!).queryByText("hello from alice")).not.toBeInTheDocument();
    expect(within(paneEls()[0]!).getByTestId("pane-empty")).toBeInTheDocument();
  });

  it("an empty pane explains how to populate it", async () => {
    await seedTwoAgentTranscripts();
    const paneId = moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    const pane1 = layoutFor(PROJECT_ID, ROSTER_IDS).panes[0]!.id;
    // Move bob back, emptying pane 2 (emptied panes stay open).
    const { moveAgentToPane } = await import("$lib/state/transcriptPanes.svelte");
    moveAgentToPane(PROJECT_ID, ROSTER_IDS, BOB.id, pane1);
    renderPanes();

    expect(layoutFor(PROJECT_ID, ROSTER_IDS).panes[1]!.id).toBe(paneId);
    const empty = within(paneEls()[1]!).getByTestId("pane-empty");
    expect(empty).toHaveTextContent(/move one here/i);
    // The populate instruction interpolates the actual pane name (the sidebar
    // menu item literally reads "Move to {pane}").
    expect(empty).toHaveTextContent(/move to pane 2/i);
    // Pane-mechanics tips ride along: targeting, minimize indicators, maximize.
    expect(empty).toHaveTextContent(/windows onto the same conversation/i);
    expect(empty).toHaveTextContent(/spinner while their agents work/i);
  });

  it("an empty pane is not a send target: no header affordance, Cmd+click is inert", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    const pane1 = layoutFor(PROJECT_ID, ROSTER_IDS).panes[0]!.id;
    const { moveAgentToPane } = await import("$lib/state/transcriptPanes.svelte");
    moveAgentToPane(PROJECT_ID, ROSTER_IDS, BOB.id, pane1); // empties pane 2
    setRecipients(PROJECT_ID, [ALICE.id]);
    renderPanes();

    const paneB = paneEls()[1]!;
    // The name remains available for rename, but not as a send target.
    expect(within(paneB).getByTestId("pane-name")).toBeInTheDocument();

    // Cmd+click targeting an empty pane would only clear the recipient set.
    await fireEvent.click(paneB, { metaKey: true });
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
    // And because it changed nothing, it must not pull focus into the composer —
    // otherwise focus moves while the old recipients stay selected (mis-send).
    expect(focusSpy).not.toHaveBeenCalled();
  });
});

describe("targeting", () => {
  it("Cmd+click anywhere in a pane targets it; plain click never does", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [BOB.id]);
    renderPanes();

    // Plain click inside pane A (reading) leaves the draft target untouched.
    await fireEvent.click(paneEls()[0]!);
    expect(selectionFor(PROJECT_ID)).toEqual([BOB.id]);

    await fireEvent.click(paneEls()[0]!, { metaKey: true });
    expect(selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
  });

  it("modified Cmd-click does not target a pane", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [BOB.id]);
    renderPanes();

    await fireEvent.click(paneEls()[0]!, { metaKey: true, altKey: true });
    expect(selectionFor(PROJECT_ID)).toEqual([BOB.id]);

    await fireEvent.click(paneEls()[0]!, { metaKey: true, shiftKey: true });
    expect(selectionFor(PROJECT_ID)).toEqual([BOB.id]);
  });

  it("Cmd+click's mousedown is prevented so an already-focused composer keeps focus", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    // A prevented mousedown keeps focus put (no blur → no ring flicker). A plain
    // or modified mousedown is left alone so reading/selection is unaffected.
    // `fireEvent` resolves to false when the event was cancelled (preventDefault).
    expect(await fireEvent.mouseDown(paneEls()[0]!, { metaKey: true })).toBe(false);
    expect(await fireEvent.mouseDown(paneEls()[0]!)).toBe(true);
    expect(await fireEvent.mouseDown(paneEls()[0]!, { metaKey: true, altKey: true })).toBe(true);
  });

  it("Cmd+click a populated pane requests compose focus so the user can type immediately", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    // Plain click reads — it must not pull focus into the composer.
    await fireEvent.click(paneEls()[0]!);
    expect(focusSpy).not.toHaveBeenCalled();

    // Cmd+click targets the pane AND asks the composer to take focus.
    await fireEvent.click(paneEls()[0]!, { metaKey: true });
    expect(focusSpy).toHaveBeenCalledTimes(1);

    // A modified Cmd-click (not a targeting gesture) leaves focus alone.
    await fireEvent.click(paneEls()[0]!, { metaKey: true, altKey: true });
    expect(focusSpy).toHaveBeenCalledTimes(1);
  });

  it("coverage border derives from the recipient set and cannot lie", async () => {
    await seedTwoAgentTranscripts();
    const paneId = moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    const { moveAgentToPane } = await import("$lib/state/transcriptPanes.svelte");
    moveAgentToPane(PROJECT_ID, ROSTER_IDS, ALICE.id, paneId); // pane 2: alice+bob
    renderPanes();

    setRecipients(PROJECT_ID, [ALICE.id, BOB.id]);
    await Promise.resolve();
    expect(paneEls()[1]).toHaveAttribute("data-coverage", "full");
    // The indicator must be its own overlay ELEMENT: a ring on the pane
    // itself paints beneath the opaque header/transcript children and is
    // never visible (the regression a data-attribute assertion can't catch).
    expect(within(paneEls()[1]!).getByTestId("pane-coverage")).toBeInTheDocument();

    // Dropping one recipient instantly demotes the border to partial — the
    // core invariant: the visual cannot disagree with who actually receives.
    setRecipients(PROJECT_ID, [ALICE.id]);
    await Promise.resolve();
    expect(paneEls()[1]).toHaveAttribute("data-coverage", "partial");
    expect(within(paneEls()[1]!).getByTestId("pane-coverage")).toBeInTheDocument();

    setRecipients(PROJECT_ID, []);
    await Promise.resolve();
    expect(paneEls()[1]).toHaveAttribute("data-coverage", "none");
    expect(within(paneEls()[1]!).queryByTestId("pane-coverage")).not.toBeInTheDocument();
  });

  it("whole-roster selection shows every pane fully covered", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [ALICE.id, BOB.id]);
    renderPanes();
    expect(paneEls()[0]).toHaveAttribute("data-coverage", "full");
    expect(paneEls()[1]).toHaveAttribute("data-coverage", "full");
  });

  it("suppresses the coverage border while a workflow run owns the project, restores after", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    setRecipients(PROJECT_ID, [ALICE.id, BOB.id]);
    renderPanes();
    // Baseline: full coverage shows the border.
    expect(paneEls()[0]).toHaveAttribute("data-coverage", "full");
    expect(within(paneEls()[0]!).getByTestId("pane-coverage")).toBeInTheDocument();

    // A live run takes over (compose bar is replaced, sends locked out) → the
    // recipient-coverage border is meaningless and must disappear.
    workflowRuns[PROJECT_ID] = [
      {
        run_id: "r1",
        workflow: "wf",
        step: 1,
        total: 3,
        status: "running",
        reason: null,
        steps: [],
      },
    ];
    await tick();
    expect(paneEls()[0]).toHaveAttribute("data-coverage", "none");
    expect(screen.queryByTestId("pane-coverage")).not.toBeInTheDocument();

    // Run clears (complete/cancel/abandon) → the border returns unchanged.
    workflowRuns[PROJECT_ID] = [];
    await tick();
    expect(paneEls()[0]).toHaveAttribute("data-coverage", "full");
    expect(within(paneEls()[0]!).getByTestId("pane-coverage")).toBeInTheDocument();
  });
});

describe("Cmd-held target overlay", () => {
  it("arms only after pointer movement while Cmd is held, then disarms on Cmd-up", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    await fireEvent.pointerEnter(paneEls()[0]!);
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    await fireEvent.keyDown(window, { key: "Meta" });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    await fireEvent.pointerMove(window, { metaKey: true });
    expect(screen.getByTestId("pane-target-overlay")).toBeInTheDocument();

    await fireEvent.keyUp(window, { key: "Meta" });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();
  });

  it("does not arm when Cmd is combined with another modifier", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    await fireEvent.pointerEnter(paneEls()[0]!);
    await fireEvent.keyDown(window, { key: "Meta", metaKey: true, altKey: true });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    await fireEvent.keyDown(window, { key: "Alt", metaKey: true, altKey: true });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    await fireEvent.keyUp(window, { key: "Alt", metaKey: true });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    await fireEvent.pointerMove(window, { metaKey: true });
    expect(screen.getByTestId("pane-target-overlay")).toBeInTheDocument();

    await fireEvent.keyDown(window, { key: "Shift", metaKey: true, shiftKey: true });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();
  });

  it("suppresses the overlay during non-modifier Cmd chords", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    await fireEvent.pointerEnter(paneEls()[0]!);
    await fireEvent.keyDown(window, { key: "Meta" });
    await fireEvent.pointerMove(window, { metaKey: true });
    expect(screen.getByTestId("pane-target-overlay")).toBeInTheDocument();

    await fireEvent.keyDown(window, { key: "c", metaKey: true });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    // A chord key is down, so this movement must NOT re-arm — the pointer's own
    // modifier state is what decides, and `c` is not a modifier the overlay wants.
    await fireEvent.pointerMove(window, { metaKey: true });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    await fireEvent.keyUp(window, { key: "c", metaKey: true });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    await fireEvent.pointerMove(window, { metaKey: true });
    expect(screen.getByTestId("pane-target-overlay")).toBeInTheDocument();
  });

  it("does not arm from pointer movement during a non-modifier Cmd chord", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    await fireEvent.pointerEnter(paneEls()[0]!);
    await fireEvent.keyDown(window, { key: "v", metaKey: true });
    await fireEvent.pointerMove(window);

    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();
  });

  it("does not advertise Cmd-click targeting over an empty pane", async () => {
    await seedTwoAgentTranscripts();
    const emptyPaneId = moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    const firstPaneId = layoutFor(PROJECT_ID, ROSTER_IDS).panes[0]!.id;
    moveAgentToPane(PROJECT_ID, ROSTER_IDS, BOB.id, firstPaneId);
    renderPanes();

    const emptyPane = paneEls().find((pane) => pane.dataset.paneId === emptyPaneId);
    if (emptyPane === undefined) throw new Error("expected empty pane");

    await fireEvent.pointerEnter(emptyPane, { metaKey: true });
    await fireEvent.keyDown(window, { key: "Meta" });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    await fireEvent.pointerEnter(paneEls()[0]!, { metaKey: true });
    expect(screen.getByTestId("pane-target-overlay")).toBeInTheDocument();
  });

  it("follows the hovered pane", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    await fireEvent.keyDown(window, { key: "Meta" });
    await fireEvent.pointerEnter(paneEls()[1]!, { metaKey: true });
    const overlay = screen.getByTestId("pane-target-overlay");
    expect(paneEls()[1]).toContainElement(overlay);

    await fireEvent.pointerLeave(paneEls()[1]!);
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();
  });

  it("recovers when the Cmd keyup never arrives", async () => {
    // Reported symptom: after forking, hovering a pane offered Cmd-click
    // targeting with no key held, on every pane, permanently. Whatever swallows
    // the keyup (a remount mid-chord, an OS-level shortcut), the armed state had
    // no way back — keyup and blur were its only exits, and both had already
    // been missed. Moving the pointer without Cmd must clear it, because that
    // event proves Cmd is not down.
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    await fireEvent.pointerEnter(paneEls()[0]!);
    await fireEvent.keyDown(window, { key: "Meta" });
    await fireEvent.pointerMove(window, { metaKey: true });
    expect(screen.getByTestId("pane-target-overlay")).toBeInTheDocument();

    // The keyup is lost — no keyUp, no blur.
    await fireEvent.pointerMove(window);
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();

    // And it stays cleared while hovering around, rather than flickering back.
    await fireEvent.pointerEnter(paneEls()[1]!);
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();
  });

  it("stays disarmed when a chord key's keyup arrives stamped with Cmd after Cmd is up", async () => {
    // Reported symptom: ⌘Enter in the composer sent the message, and the pane
    // under the cursor kept the targeting ring with nothing held until the mouse
    // moved. Releasing ⌘ and Enter together can deliver Enter's keyup stamped
    // `metaKey: true` *after* the Meta keyup, and the re-arm believed it — so the
    // state went back to armed with nothing left to clear it. The re-arm now
    // needs a Meta keydown that has not been released.
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    await fireEvent.pointerEnter(paneEls()[0]!);
    await fireEvent.keyDown(window, { key: "Meta" });
    await fireEvent.keyDown(window, { key: "Enter", metaKey: true });
    await fireEvent.keyUp(window, { key: "Meta" });
    await fireEvent.keyUp(window, { key: "Enter", metaKey: true });

    // The send hides the compose box, and the pane growing under a stationary
    // cursor is what WebKit reports as pointer movement — carrying the same stale
    // modifier flag. That is the event that used to raise the ring.
    await fireEvent.pointerMove(window, { metaKey: true });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();
  });

  it("re-arms after a chord key is released while Cmd is genuinely still down", async () => {
    // The other side of the same gate: Enter released first, ⌘ still held, so the
    // user is back to a plain ⌘ hold and the preview must return. Holding this
    // down keeps the fix above from becoming "keyups never re-arm."
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    await fireEvent.pointerEnter(paneEls()[0]!);
    await fireEvent.keyDown(window, { key: "Meta" });
    await fireEvent.keyDown(window, { key: "Enter", metaKey: true });
    await fireEvent.keyUp(window, { key: "Enter", metaKey: true });
    await fireEvent.pointerMove(window, { metaKey: true });
    expect(screen.getByTestId("pane-target-overlay")).toBeInTheDocument();

    await fireEvent.keyUp(window, { key: "Meta" });
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();
  });

  it("disarms on window blur (Cmd+Tab away loses the keyup)", async () => {
    await seedTwoAgentTranscripts();
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    await fireEvent.pointerEnter(paneEls()[0]!);
    await fireEvent.keyDown(window, { key: "Meta" });
    await fireEvent.pointerMove(window, { metaKey: true });
    expect(screen.getByTestId("pane-target-overlay")).toBeInTheDocument();

    await fireEvent.blur(window);
    expect(screen.queryByTestId("pane-target-overlay")).not.toBeInTheDocument();
  });
});

describe("empty-project and onboarding states", () => {
  it("a project with no agents shows the add-agent empty state instead of panes", async () => {
    const onAddAgent = vi.fn();
    render(TranscriptPanes, {
      props: { projectId: PROJECT_ID, agents: [], onAddAgent },
    });

    expect(screen.getByTestId("project-no-agents")).toBeInTheDocument();
    expect(screen.queryByTestId("transcript-panes")).not.toBeInTheDocument();
    expect(screen.queryByTestId("pane-empty")).not.toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("project-no-agents-add"));
    expect(onAddAgent).toHaveBeenCalledTimes(1);
  });

  it("the add-agent CTA is omitted when no handler is wired", async () => {
    render(TranscriptPanes, { props: { projectId: PROJECT_ID, agents: [] } });

    expect(screen.getByTestId("project-no-agents")).toBeInTheDocument();
    expect(screen.queryByTestId("project-no-agents-add")).not.toBeInTheDocument();
  });

  it("a blank un-split project shows the orientation block", async () => {
    const state = await loadState();
    await state.registerAgent(ALICE);
    await state.registerAgent(BOB);
    renderPanes();

    expect(screen.getByTestId("transcript-onboarding")).toBeInTheDocument();
  });

  it("split panes keep the one-line empty state, not the orientation block", async () => {
    const state = await loadState();
    await state.registerAgent(ALICE);
    await state.registerAgent(BOB);
    moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
    renderPanes();

    expect(screen.queryByTestId("transcript-onboarding")).not.toBeInTheDocument();
    expect(screen.getAllByText(/no messages yet/i).length).toBeGreaterThan(0);
  });
});
