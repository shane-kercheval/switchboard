import { afterEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { tick } from "svelte";
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import TranscriptNavigator from "./TranscriptNavigator.svelte";
import type { AgentRecord } from "$lib/types";

const invokeMock = vi.fn<(_cmd: string, _args?: Record<string, unknown>) => Promise<unknown>>(
  async () => null,
);
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => invokeMock(cmd, args),
  convertFileSrc: (p: string) => `asset://localhost/${p}`,
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock("$lib/native", () => ({ copyText: vi.fn(async () => undefined) }));

const state = await import("$lib/state/index.svelte");
const jump = await import("$lib/state/transcriptJump.svelte");
const panes = await import("$lib/state/transcriptPanes.svelte");
const pins = await import("$lib/state/messagePins.svelte");

const PROJECT_ID = "00000000-0000-7000-8000-0000000000ff";
const OTHER_PROJECT_ID = "00000000-0000-7000-8000-0000000000ee";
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
  ...ALICE,
  id: "00000000-0000-7000-8000-000000000bbb",
  name: "bob",
  session_locator: { uuid: "00000000-0000-7000-8000-000000000002" },
};
const CAROL: AgentRecord = {
  ...ALICE,
  id: "00000000-0000-7000-8000-000000000ccc",
  project_id: OTHER_PROJECT_ID,
  name: "carol",
  session_locator: { uuid: "00000000-0000-7000-8000-000000000003" },
};

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  state._testing.reset();
  jump._testing.reset();
  panes._testing.reset();
  pins._testing.reset();
  invokeMock.mockReset();
  invokeMock.mockResolvedValue(null);
});

async function seed(): Promise<void> {
  await state.registerAgent(ALICE);
  await state.registerAgent(BOB);
  state.transcripts[ALICE.id] = [
    {
      role: "user",
      turn_id: "u-1",
      agent_id: ALICE.id,
      started_at: "2026-05-16T00:00:00Z",
      text: "fix the login bug",
      send_id: "send-1",
    },
    {
      role: "agent",
      turn_id: "turn-a",
      agent_id: ALICE.id,
      started_at: "2026-05-16T00:00:01Z",
      status: "complete",
      hydration_key: "message-a",
      items: [{ item_kind: "text", kind: "text", text: "deployed the fix" }],
    },
  ];
  state.transcripts[BOB.id] = [
    {
      role: "agent",
      turn_id: "turn-b",
      agent_id: BOB.id,
      started_at: "2026-05-16T00:00:02Z",
      status: "complete",
      hydration_key: "message-b",
      items: [{ item_kind: "text", kind: "text", text: "reviewing the change" }],
    },
  ];
}

function props() {
  return { projectId: PROJECT_ID, agents: [ALICE, BOB] };
}

async function openNavigator(): Promise<void> {
  await fireEvent.click(screen.getByTestId("transcript-navigator-toggle"));
  await screen.findByTestId("navigator-ready");
}

describe("TranscriptNavigator", () => {
  it("paints a loading shell immediately and applies type-ahead after indexing", async () => {
    await seed();
    vi.useFakeTimers();
    render(TranscriptNavigator, { props: props() });

    await fireEvent.click(screen.getByTestId("transcript-navigator-toggle"));
    await tick();

    expect(screen.getByTestId("dialog-content")).toBeInTheDocument();
    expect(screen.getByTestId("navigator-loading")).toHaveTextContent("Preparing messages");
    expect(screen.getByTestId("navigator-search")).not.toBeDisabled();
    expect(screen.queryByTestId("navigator-empty")).not.toBeInTheDocument();

    await fireEvent.input(screen.getByTestId("navigator-search"), {
      target: { value: "deployed" },
    });
    await vi.runAllTimersAsync();
    await tick();

    expect(screen.queryByTestId("navigator-loading")).not.toBeInTheDocument();
    expect(screen.getAllByTestId("navigator-entry")).toHaveLength(1);
    expect(screen.getByTestId("navigator-entry")).toHaveTextContent("deployed the fix");
  });

  it("coalesces continuous streaming into a prompt initial build and throttled refresh", async () => {
    await seed();
    vi.useFakeTimers();
    vi.spyOn(globalThis, "requestAnimationFrame").mockImplementation(
      (callback) => setTimeout(() => callback(performance.now()), 16) as unknown as number,
    );
    vi.spyOn(globalThis, "cancelAnimationFrame").mockImplementation((handle) => {
      clearTimeout(handle);
    });
    render(TranscriptNavigator, { props: props() });

    await fireEvent.click(screen.getByTestId("transcript-navigator-toggle"));
    await tick();

    const appendTurn = (index: number): void => {
      state.setTranscript(ALICE.id, [
        ...(state.transcripts[ALICE.id] ?? []),
        {
          role: "agent",
          turn_id: `stream-${index}`,
          agent_id: ALICE.id,
          started_at: `2026-05-16T00:00:${String(index + 3).padStart(2, "0")}Z`,
          status: "streaming",
          items: [{ item_kind: "text", kind: "text", text: `stream update ${index}` }],
        },
      ]);
    };

    for (let index = 0; index < 2; index += 1) {
      appendTurn(index);
      await tick();
      await vi.advanceTimersByTimeAsync(15);
    }
    await tick();
    expect(screen.queryByTestId("navigator-loading")).not.toBeInTheDocument();
    expect(screen.getByText("stream update 1")).toBeInTheDocument();

    for (let index = 2; index < 20; index += 1) {
      appendTurn(index);
      await tick();
    }
    await vi.advanceTimersByTimeAsync(200);
    await tick();
    expect(screen.queryByText("stream update 19")).not.toBeInTheDocument();

    await vi.advanceTimersByTimeAsync(100);
    await tick();
    expect(screen.getByText("stream update 19")).toBeInTheDocument();
  });

  it("discards an initial build after close and starts fresh when reopened", async () => {
    await seed();
    vi.useFakeTimers();
    render(TranscriptNavigator, { props: props() });

    await fireEvent.click(screen.getByTestId("transcript-navigator-toggle"));
    await tick();
    expect(screen.getByTestId("navigator-loading")).toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("dialog-close"));
    await tick();
    await vi.advanceTimersByTimeAsync(20);
    expect(screen.queryByTestId("dialog-content")).not.toBeInTheDocument();

    state.setTranscript(ALICE.id, [
      ...(state.transcripts[ALICE.id] ?? []),
      {
        role: "agent",
        turn_id: "after-reopen",
        agent_id: ALICE.id,
        started_at: "2026-05-16T00:00:03Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "fresh after reopen" }],
      },
    ]);
    await fireEvent.click(screen.getByTestId("transcript-navigator-toggle"));
    await tick();
    expect(screen.getByTestId("navigator-loading")).toBeInTheDocument();

    await vi.advanceTimersByTimeAsync(20);
    await tick();
    expect(screen.queryByTestId("navigator-loading")).not.toBeInTheDocument();
    expect(screen.getByText("fresh after reopen")).toBeInTheDocument();
  });

  it("switches a pending index to the new project and returns to loading", async () => {
    await seed();
    await state.registerAgent(CAROL);
    state.transcripts[CAROL.id] = [
      {
        role: "agent",
        turn_id: "carol-turn",
        agent_id: CAROL.id,
        started_at: "2026-05-16T00:00:04Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "carol project result" }],
      },
    ];
    const view = render(TranscriptNavigator, { props: props() });
    await openNavigator();
    state.setTranscript(ALICE.id, [
      ...(state.transcripts[ALICE.id] ?? []),
      {
        role: "agent",
        turn_id: "stale-pending-turn",
        agent_id: ALICE.id,
        started_at: "2026-05-16T00:00:05Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "stale pending result" }],
      },
    ]);
    await tick();

    await view.rerender({ projectId: OTHER_PROJECT_ID, agents: [CAROL] });
    await tick();
    expect(screen.getByTestId("navigator-loading")).toHaveTextContent("Preparing messages");
    expect(screen.queryByText("deployed the fix")).not.toBeInTheDocument();

    await screen.findByTestId("navigator-ready");
    expect(screen.getByText("carol project result")).toBeInTheDocument();
    expect(screen.queryByText("deployed the fix")).not.toBeInTheDocument();
    expect(screen.queryByText("stale pending result")).not.toBeInTheDocument();
  });

  it("keeps local controls usable while indexing and waits for trusted pins", async () => {
    await seed();
    let resolvePins!: (pins: unknown[]) => void;
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd !== "list_message_pins") return null;
      return await new Promise<unknown[]>((resolve) => {
        resolvePins = resolve;
      });
    });
    render(TranscriptNavigator, { props: props() });

    await fireEvent.click(screen.getByTestId("transcript-navigator-toggle"));
    await tick();

    expect(screen.getByTestId("navigator-role")).not.toHaveAttribute("aria-disabled", "true");
    expect(screen.getByTestId("navigator-sort")).not.toBeDisabled();
    expect(screen.getByTestId("navigator-pinned-filter")).toBeDisabled();

    resolvePins([]);
    await waitFor(() => expect(screen.getByTestId("navigator-pinned-filter")).not.toBeDisabled());
  });

  it("opens to a flat list of all messages, newest-first by default; the sort toggle flips it", async () => {
    await seed();
    render(TranscriptNavigator, { props: props() });

    expect(screen.queryByTestId("transcript-navigator")).toBeNull();
    await openNavigator();

    // Newest-first: bob (00:02) → alice (00:01) → You (00:00).
    const rowKeys = () =>
      screen.getAllByTestId("navigator-entry").map((e) => e.getAttribute("data-row-key"));
    expect(rowKeys()).toEqual(["a:turn-b", "a:turn-a", "u:send-1"]);

    await fireEvent.click(screen.getByTestId("navigator-sort"));
    expect(rowKeys()).toEqual(["u:send-1", "a:turn-a", "a:turn-b"]);
  });

  it("refreshes the ready index when an open transcript changes", async () => {
    await seed();
    render(TranscriptNavigator, { props: props() });
    await openNavigator();

    state.setTranscript(ALICE.id, [
      ...(state.transcripts[ALICE.id] ?? []),
      {
        role: "agent",
        turn_id: "turn-new",
        agent_id: ALICE.id,
        started_at: "2026-05-16T00:00:03Z",
        status: "complete",
        hydration_key: "message-new",
        items: [{ item_kind: "text", kind: "text", text: "new streamed answer" }],
      },
    ]);

    await waitFor(() =>
      expect(
        screen.getAllByTestId("navigator-entry").map((entry) => entry.getAttribute("data-row-key")),
      ).toContain("a:turn-new"),
    );
    expect(screen.queryByTestId("navigator-loading")).not.toBeInTheDocument();
  });

  it("keeps the find tooltip closed after opening and closing the dialog", async () => {
    await seed();
    render(TranscriptNavigator, { props: props() });

    const toggle = screen.getByTestId("transcript-navigator-toggle");
    vi.useFakeTimers({ shouldAdvanceTime: true });
    await fireEvent.pointerEnter(toggle);
    await vi.advanceTimersByTimeAsync(500);
    expect(await screen.findByTestId("tooltip-content")).toHaveTextContent("Find messages");

    await fireEvent.click(toggle);
    expect(screen.getByTestId("dialog-content")).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByTestId("tooltip-content")).not.toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("dialog-close"));
    await waitFor(() => expect(screen.queryByTestId("dialog-content")).not.toBeInTheDocument());
    await tick();
    await fireEvent.pointerMove(toggle);
    await vi.advanceTimersByTimeAsync(1_000);
    // Tooltip content is mounted only while open, so absence means it stayed closed.
    expect(screen.queryByTestId("tooltip-content")).not.toBeInTheDocument();

    await fireEvent.pointerLeave(toggle);
    await fireEvent.pointerEnter(toggle);
    await vi.advanceTimersByTimeAsync(700);
    await waitFor(() =>
      expect(screen.getByTestId("tooltip-content")).toHaveAttribute("data-state", "delayed-open"),
    );
    expect(screen.getByTestId("tooltip-content")).toHaveTextContent("Find messages");
  });

  it("keeps a visible find tooltip closed when the dialog opens externally", async () => {
    await seed();
    render(TranscriptNavigator, { props: props() });

    const toggle = screen.getByTestId("transcript-navigator-toggle");
    vi.useFakeTimers({ shouldAdvanceTime: true });
    await fireEvent.pointerEnter(toggle);
    await vi.advanceTimersByTimeAsync(500);
    expect(await screen.findByTestId("tooltip-content")).toHaveTextContent("Find messages");

    jump.navigatorState.open = true;
    await tick();
    expect(screen.getByTestId("dialog-content")).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByTestId("tooltip-content")).not.toBeInTheDocument());

    await fireEvent.click(screen.getByTestId("dialog-close"));
    await waitFor(() => expect(screen.queryByTestId("dialog-content")).not.toBeInTheDocument());
    await tick();
    await fireEvent.pointerMove(toggle);
    await vi.advanceTimersByTimeAsync(1_000);
    // Tooltip content is mounted only while open, so absence means it stayed closed.
    expect(screen.queryByTestId("tooltip-content")).not.toBeInTheDocument();

    await fireEvent.pointerLeave(toggle);
    await fireEvent.pointerEnter(toggle);
    await vi.advanceTimersByTimeAsync(700);
    await waitFor(() =>
      expect(screen.getByTestId("tooltip-content")).toHaveAttribute("data-state", "delayed-open"),
    );
    expect(screen.getByTestId("tooltip-content")).toHaveTextContent("Find messages");
  });

  it("type-to-filter narrows the list; the role filter composes with it", async () => {
    await seed();
    render(TranscriptNavigator, { props: props() });
    await openNavigator();
    vi.useFakeTimers();

    const search = screen.getByTestId("navigator-search");
    await fireEvent.input(search, {
      target: { value: "  FIX  " },
    });
    expect(search).toHaveValue("  FIX  ");
    expect(screen.getAllByTestId("navigator-entry")).toHaveLength(3);
    vi.advanceTimersByTime(179);
    expect(screen.getAllByTestId("navigator-entry")).toHaveLength(3);
    vi.advanceTimersByTime(1);
    await tick();
    expect(screen.getAllByTestId("navigator-entry")).toHaveLength(2);

    await fireEvent.click(screen.getByText("Agents"));
    const entries = screen.getAllByTestId("navigator-entry");
    expect(entries).toHaveLength(1);
    expect(entries[0]).toHaveTextContent("alice");

    await fireEvent.input(search, {
      target: { value: "zzz" },
    });
    vi.advanceTimersByTime(180);
    await tick();
    expect(screen.queryAllByTestId("navigator-entry")).toHaveLength(0);
    expect(screen.getByTestId("navigator-empty")).toHaveTextContent("No matches.");
  });

  it("flushes pending type-ahead before Enter jumps", async () => {
    await seed();
    render(TranscriptNavigator, { props: props() });
    await openNavigator();

    const search = screen.getByTestId("navigator-search");
    await fireEvent.input(search, { target: { value: "reviewing" } });
    await fireEvent.keyDown(search, { key: "Enter" });

    expect(jump.jumpRequest.rowKey).toBe("a:turn-b");
    expect(screen.queryByTestId("transcript-navigator")).toBeNull();
  });

  it.each(["ArrowDown", "ArrowUp"] as const)(
    "flushes pending type-ahead before %s navigates",
    async (key) => {
      await seed();
      render(TranscriptNavigator, { props: props() });
      await openNavigator();

      const search = screen.getByTestId("navigator-search");
      await fireEvent.input(search, { target: { value: "reviewing" } });
      await fireEvent.keyDown(search, { key });

      const entries = screen.getAllByTestId("navigator-entry");
      expect(entries).toHaveLength(1);
      expect(entries[0]).toHaveTextContent("reviewing the change");
    },
  );

  it("↑/↓ move the highlight with the preview following; ↵ jumps and closes", async () => {
    await seed();
    render(TranscriptNavigator, { props: props() });
    await openNavigator();

    const search = screen.getByTestId("navigator-search");
    await fireEvent.keyDown(search, { key: "ArrowDown" });
    await tick();
    expect(screen.getAllByTestId("navigator-entry")[1]).toHaveAttribute("aria-selected", "true");
    // Keyboard movement shows the preview immediately (no hover debounce).
    expect(screen.getByTestId("navigator-preview")).toHaveTextContent("deployed the fix");

    await fireEvent.keyDown(search, { key: "Enter" });
    // Jump addressed to alice's pane (the unified default) with her turn's row key.
    expect(jump.jumpRequest.rowKey).toBe("a:turn-a");
    expect(jump.jumpRequest.projectId).toBe(PROJECT_ID);
    expect(jump.jumpRequest.paneId).not.toBeNull();
    expect(screen.queryByTestId("transcript-navigator")).toBeNull(); // closed
  });

  it("renders the complete selected message in the scrollable preview", async () => {
    await seed();
    const turn = state.transcripts[ALICE.id]?.[1];
    if (turn?.role !== "agent") throw new Error("expected seeded agent turn");
    turn.items = [
      {
        item_kind: "text",
        kind: "text",
        text: `start ${"x".repeat(1_600)} complete-message-tail`,
      },
    ];
    render(TranscriptNavigator, { props: props() });
    await openNavigator();

    await fireEvent.keyDown(screen.getByTestId("navigator-search"), { key: "ArrowDown" });
    await tick();

    const preview = screen.getByTestId("navigator-preview");
    expect(preview).toHaveClass("overflow-y-auto");
    expect(preview).toHaveTextContent("complete-message-tail");
    expect(screen.queryByTestId("navigator-preview-truncated")).toBeNull();
  });

  it("clicking an entry jumps and closes the overlay", async () => {
    await seed();
    render(TranscriptNavigator, { props: props() });
    await openNavigator();

    const userEntry = screen
      .getAllByTestId("navigator-entry")
      .find((e) => e.getAttribute("data-row-key") === "u:send-1");
    await fireEvent.click(userEntry!);

    expect(jump.jumpRequest.rowKey).toBe("u:send-1");
    // The overlay is bound to the shared store; jumping closes it.
    expect(jump.navigatorState.open).toBe(false);
    await tick();
    expect(screen.queryByTestId("transcript-navigator")).toBeNull();
  });

  it("pins from a result without navigating and filters to pinned messages", async () => {
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "list_message_pins") return [];
      if (cmd === "set_message_pin") {
        return args?.pinned ? [{ key: args.key, pinned_at: "2026-08-07T12:00:00Z" }] : [];
      }
      return null;
    });
    await seed();
    render(TranscriptNavigator, { props: props() });
    await openNavigator();

    const firstPin = screen.getAllByTestId("navigator-entry-pin")[0]!;
    await fireEvent.click(firstPin);
    expect(jump.jumpRequest.rowKey).toBeNull();
    expect(jump.navigatorState.open).toBe(true);
    await waitFor(() => expect(firstPin).toHaveAttribute("aria-pressed", "true"));

    await fireEvent.click(screen.getByTestId("navigator-pinned-filter"));
    expect(screen.getAllByTestId("navigator-entry")).toHaveLength(1);
    expect(screen.getByTestId("navigator-entry")).toHaveTextContent("bob");
  });

  it("disables entries whose agent is hidden in its pane; clicking one is a no-op", async () => {
    await seed();
    panes.toggleAgentHidden(PROJECT_ID, [ALICE.id, BOB.id], BOB.id);
    render(TranscriptNavigator, { props: props() });
    await openNavigator();

    const bobEntry = screen
      .getAllByTestId("navigator-entry")
      .find((e) => e.getAttribute("data-row-key") === "a:turn-b");
    expect(bobEntry).toHaveAttribute("aria-disabled", "true");

    await fireEvent.click(bobEntry!);
    expect(jump.jumpRequest.rowKey).toBeNull(); // disabled → no jump
    expect(jump.navigatorState.open).toBe(true); // stays open
  });

  it("shows the empty state on a project with no messages", async () => {
    await state.registerAgent(ALICE);
    render(TranscriptNavigator, { props: { projectId: PROJECT_ID, agents: [ALICE] } });
    await openNavigator();
    expect(screen.getByTestId("navigator-empty")).toHaveTextContent("No messages yet.");
  });

  it("reports the complete result count and list position metadata", async () => {
    await state.registerAgent(ALICE);
    state.transcripts[ALICE.id] = Array.from({ length: 120 }, (_, index) => ({
      role: "agent" as const,
      turn_id: `turn-${index}`,
      agent_id: ALICE.id,
      started_at: new Date(Date.UTC(2026, 4, 16, 0, 0, index)).toISOString(),
      status: "complete" as const,
      items: [{ item_kind: "text" as const, kind: "text" as const, text: `message ${index}` }],
    }));
    render(TranscriptNavigator, { props: { projectId: PROJECT_ID, agents: [ALICE] } });
    await openNavigator();

    expect(screen.getByTestId("navigator-count")).toHaveTextContent("120 messages");
    const newestEntry = screen.getAllByTestId("navigator-entry")[0];
    expect(newestEntry).toHaveAttribute("data-row-key", "a:turn-119");
    expect(newestEntry).toHaveAttribute("aria-posinset", "1");
    expect(newestEntry).toHaveAttribute("aria-setsize", "120");
  });
});
