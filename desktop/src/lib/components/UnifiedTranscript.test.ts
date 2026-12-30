import { placeRegisteredFork } from "../../../tests/forkPlacementFixture";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { tick } from "svelte";
import type {
  AgentRecord,
  ConversationItem,
  NormalizedEvent,
  ProjectConversation,
} from "$lib/types";
import { HEARTBEAT_TIMEOUT_MS } from "$lib/types";
import { agentCopy } from "$lib/agentCopy.svelte";
// Static import so the component-tree transform happens at module collection,
// not inside the first test's timeout (cold CI transforms have no vite cache).
// `vi.mock` is hoisted above imports, so the mocks below still apply.
import UnifiedTranscript from "./UnifiedTranscript.svelte";
import {
  hasOverrides,
  setProjectCompact,
  toggleKey,
  _testing as previewState,
} from "$lib/state/transcriptPreview.svelte";
import type { Turn } from "$lib/state/index.svelte";
import { EXPANDED_RECENT_SENDS, INITIAL_WINDOW, REVEAL_BATCH } from "$lib/state/unified";
import { WORKFLOW_AUTHORING_GUIDE_URL } from "$lib/workflowAuthoring";
import stoppedAntigravityReply from "../../../tests/fixtures/stopped-antigravity-reply.json";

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

function fireTo(channel: string, event: NormalizedEvent): void {
  const cb = listeners.get(channel);
  if (cb === undefined) throw new Error(`no listener for ${channel}`);
  cb({ payload: event });
}

// jsdom has no IntersectionObserver; the upward-reveal sentinel uses one. This
// controllable stub captures the component's callback so a test can simulate the
// sentinel scrolling into view (`fireIntersect`). Geometry/scroll preservation
// is layout-coupled and lives in the browser suite; jsdom drives the cursor.
let intersectionCallback: IntersectionObserverCallback | null = null;
class MockIntersectionObserver implements IntersectionObserver {
  readonly root = null;
  readonly rootMargin = "";
  readonly scrollMargin = "";
  readonly thresholds: ReadonlyArray<number> = [];
  constructor(cb: IntersectionObserverCallback) {
    intersectionCallback = cb;
  }
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
  takeRecords(): IntersectionObserverEntry[] {
    return [];
  }
}
globalThis.IntersectionObserver =
  MockIntersectionObserver as unknown as typeof IntersectionObserver;

function fireIntersect(): void {
  intersectionCallback?.([{ isIntersecting: true } as IntersectionObserverEntry], {
    root: null,
    rootMargin: "",
    thresholds: [],
  } as unknown as IntersectionObserver);
}

// `revealOlder` releases its one-batch latch on the next animation frame, so a
// second reveal must wait for it.
function raf(): Promise<void> {
  return new Promise((resolve) => requestAnimationFrame(() => resolve()));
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

beforeEach(() => {
  listeners.clear();
  invokeMock.mockReset();
  intersectionCallback = null;
  agentCopy.set("last_answer_block");
  // Default the suite to expanded rendering so behavioral tests state the mode
  // they exercise. Compact mode is on by default in the app, so the
  // compact/fan-out-control describes opt back into it explicitly.
  setProjectCompact(PROJECT_ID, false);
});

const SEND_1 = "00000000-0000-7000-8000-0000000000d1";

afterEach(async () => {
  // Unmount before resetting stores. The library's own cleanup hook runs after
  // this one, so without it the previous test's transcript is still mounted
  // when its stores reset — and reloads its pins into the fresh store, leaking
  // them into the next test. The later automatic cleanup is then a no-op.
  cleanup();
  const { _testing } = await loadState();
  _testing.reset();
  (await import("$lib/state/workspace.svelte"))._testing.reset();
  previewState.reset();
  (await import("$lib/state/transcriptJump.svelte"))._testing.reset();
  (await import("$lib/state/messagePins.svelte"))._testing.reset();
});

describe("UnifiedTranscript", () => {
  it("renders empty-state message when no turns exist", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByText(/no messages yet/i)).toBeInTheDocument();
    // Without showOnboarding (split panes), the one-line placeholder renders,
    // not the orientation block — the block must not repeat per pane.
    expect(screen.getByText(/type a prompt below/i)).toBeInTheDocument();
    expect(screen.queryByTestId("transcript-onboarding")).not.toBeInTheDocument();
    expect(screen.queryByTestId("transcript-onboarding-approval-warning")).not.toBeInTheDocument();
  });

  it("renders the orientation block on the empty state when showOnboarding is set", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], showOnboarding: true },
    });

    const block = screen.getByTestId("transcript-onboarding");
    expect(block).toHaveTextContent(/each agent is its own conversation/i);
    expect(block).toHaveTextContent(/split the view into panes/i);
    expect(block).toHaveTextContent(/pick recipients, then send/i);
    expect(block).toHaveTextContent(/send to several agents at once/i);
    expect(block).toHaveTextContent(/relay with forward/i);
    expect(block).toHaveTextContent(/reuse saved prompts/i);
    expect(block).toHaveTextContent(/automate with workflows/i);
    // The authoring-guide URLs render verbatim — the point is that the user
    // can copy one into a message so an agent fetches the guide.
    expect(block).toHaveTextContent(WORKFLOW_AUTHORING_GUIDE_URL);
    expect(block).toHaveTextContent(
      "https://github.com/shane-kercheval/switchboard/blob/main/docs/agent-instructions/prompts.md",
    );
    expect(screen.queryByText(/type a prompt below/i)).not.toBeInTheDocument();
  });

  it("the orientation block warns that agents run without approval prompts", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], showOnboarding: true },
    });

    const block = screen.getByTestId("transcript-onboarding");
    const warning = within(block).getByRole("note", {
      name: "Agents run without approval prompts",
    });
    expect(warning).toHaveAttribute("data-testid", "transcript-onboarding-approval-warning");
  });

  it("hides the orientation block once any turn exists", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        text: "first prompt",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], showOnboarding: true },
    });

    expect(screen.queryByTestId("transcript-onboarding")).not.toBeInTheDocument();
    expect(screen.queryByTestId("transcript-onboarding-approval-warning")).not.toBeInTheDocument();
  });

  it("merges turns across multiple agents in chronological order", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);

    // Directly seed transcripts to pin the merge logic without going
    // through dispatch (which would require event ordering setup).
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        text: "hi alice",
      },
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "hello!" }],
      },
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-2",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:02Z",
        text: "hi bob",
      },
      {
        role: "agent",
        turn_id: "agent-2",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:03Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "hey!" }],
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const turns = screen.getAllByTestId("turn");
    expect(turns).toHaveLength(4);
    // Chronological: alice user → alice agent → bob user → bob agent.
    expect(turns[0]).toHaveAttribute("data-role", "user");
    expect(turns[0]).toHaveTextContent("hi alice");
    expect(turns[1]).toHaveAttribute("data-role", "agent");
    expect(turns[1]).toHaveTextContent("hello!");
    expect(turns[2]).toHaveAttribute("data-role", "user");
    expect(turns[2]).toHaveTextContent("hi bob");
    expect(turns[3]).toHaveAttribute("data-role", "agent");
    expect(turns[3]).toHaveTextContent("hey!");
  });

  it("preserves insertion order on same-timestamp ties (no v4-random tie-breaker)", async () => {
    // Same-agent same-timestamp: user turn + agent turn share started_at.
    // User-turn ids are crypto.randomUUID (v4); agent ids are UUID v7.
    // A lexicographic turn_id tie-breaker would order them randomly.
    // Stable sort + transcripts[agent.id] insertion order keeps user
    // first (it was appended first by dispatchUserTurn).
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "ffffffff-ffff-4fff-8fff-ffffffffffff", // v4-random shape; sorts AFTER v7 lex
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00.000Z",
        text: "prompt",
      },
      {
        role: "agent",
        turn_id: "00000000-0000-7000-8000-000000000001", // v7-time-ordered; sorts BEFORE the v4 above
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00.000Z", // identical to user's
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "response" }],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const turns = screen.getAllByTestId("turn");
    // User must render before agent — preserved via stable sort over
    // the insertion order in transcripts[CLAUDE_AGENT.id], NOT by
    // turn_id comparison (which would put agent first because v7 < v4
    // lexicographically).
    expect(turns[0]).toHaveAttribute("data-role", "user");
    expect(turns[1]).toHaveAttribute("data-role", "agent");
  });

  it("renders the user's own turn distinctly from agent turns (role attribution, no explicit label)", async () => {
    // The user message renders as just the prompt text — no "User" label —
    // because authorship is implicit (it's the only non-agent role).
    // Recipient agents are still labeled by name on their response turns.
    // Outer container carries data-role="user" for styling / queries.
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        text: "test",
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    const turn = screen.getByTestId("turn");
    expect(turn).toHaveAttribute("data-role", "user");
    expect(turn).toHaveTextContent("test");
  });

  it("renders interleaved text/tool/text items in order", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [
          { item_kind: "text", kind: "text", text: "Running… " },
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "tool-1",
            kind: "builtin",
            name: "Bash",
            input: { command: "echo hi" },
            output: "hi\n",
            is_error: false,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
          { item_kind: "text", kind: "text", text: "Done." },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const turn = screen.getByTestId("turn");
    // The text chunks and tool are rendered in order — DOM children
    // sequence reflects items array order.
    const tool = screen.getByTestId("turn-tool");
    expect(tool).toHaveAttribute("data-tool-use-id", "tool-1");
    expect(tool).toHaveTextContent("Bash");
    expect(tool).toHaveTextContent("hi");
    // Both surrounding text chunks present.
    expect(turn).toHaveTextContent("Running…");
    expect(turn).toHaveTextContent("Done.");
  });

  it("suppresses empty tool output body while keeping the lifecycle badge", async () => {
    // Harness-agnostic rule: a completed tool with `output === ""` renders
    // the tool name + completed state but no `<pre>` output body.
    // Defends against the regression where a harness's live stream emits
    // empty `output` for read-like tools, and the body block would
    // otherwise render as a visible blank pre.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-empty-tool",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "empty-tool",
            kind: "builtin",
            name: "read_file",
            input: { file_path: "MARKER.txt" },
            output: "",
            is_error: false,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const tool = screen.getByTestId("turn-tool");
    expect(tool).toHaveTextContent("read_file");
    // Lifecycle badge: tool is completed and not an error, so no
    // "running…" or "error" annotation should appear.
    expect(tool).not.toHaveTextContent("running…");
    expect(tool).not.toHaveTextContent("error");
    // Empty output is suppressed even when expanded; input still renders.
    await fireEvent.click(within(tool).getByTestId("tool-row"));
    expect(tool.querySelector('[data-testid="tool-output"]')).toBeNull();
    expect(tool.querySelector('[data-testid="tool-input"]')).not.toBeNull();
  });

  it("collapses completed tool output by default and hides the internal builtin label", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-tool",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "tool-1",
            kind: "builtin",
            name: "Bash",
            input: { command: "echo hi" },
            output: "hi\n",
            is_error: false,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const tool = screen.getByTestId("turn-tool");
    expect(tool.querySelector('[data-testid="tool-body"]')).toBeNull();
    // An unmapped facet degrades to the raw tool name as the verb.
    expect(within(tool).getByTestId("tool-verb")).toHaveTextContent("Bash");
    expect(tool).not.toHaveTextContent("builtin");
    // Success shows the quiet muted check, not the running/error indicators.
    expect(tool.querySelector('[data-testid="tool-done"]')).not.toBeNull();
    expect(tool.querySelector('[data-testid="tool-error"]')).toBeNull();
  });

  it("keeps completed tool errors collapsed while showing an inline preview", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-tool-error",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "tool-error",
            kind: "builtin",
            name: "Read",
            input: { file_path: "missing.txt" },
            output: "File does not exist",
            is_error: true,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const tool = screen.getByTestId("turn-tool");
    expect(tool.querySelector('[data-testid="tool-body"]')).not.toBeNull();
    expect(within(tool).getByTestId("tool-status-preview")).toHaveTextContent(
      "File does not exist",
    );
    expect(tool.querySelector('[data-testid="tool-output"]')).toBeNull();
    expect(tool.querySelector('[data-testid="tool-error"]')).not.toBeNull();
  });

  it("keeps running tool calls collapsed by default", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-running-tool",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "streaming",
        items: [
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "tool-running",
            kind: "builtin",
            name: "Bash",
            input: { command: "sleep 1" },
            started_at: "2026-05-16T00:00:01Z",
          },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const tool = screen.getByTestId("turn-tool");
    expect(tool.querySelector('[data-testid="tool-body"]')).toBeNull();
    expect(tool.querySelector('[data-testid="tool-running"]')).not.toBeNull();
  });

  it("shows a Working... footer for Codex turns with empty items array (streaming)", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "streaming",
        items: [], // Codex emits one whole agent_message at the end — empty until then
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    expect(screen.getByTestId("turn-working")).toHaveTextContent("Working");
  });

  it("keeps the Working... footer at the bottom once items arrive", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "streaming",
        items: [{ item_kind: "text", kind: "text", text: "ack" }],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    expect(screen.getByTestId("turn")).toHaveTextContent("ack");
    expect(screen.getByTestId("turn-working")).toHaveTextContent("Working");
  });

  it("shows the soft, counting-up 'No response' variant when the in-flight turn is quiet", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "streaming",
        items: [],
      },
    ];
    state.runtimes[CODEX_AGENT.id] = {
      ...state.runtimes[CODEX_AGENT.id]!,
      quiet_since: new Date().toISOString(),
      in_flight_turn_id: "agent-1",
    };

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    const footer = screen.getByTestId("turn-working");
    expect(footer).toHaveTextContent("No response");
    expect(footer).not.toHaveTextContent("Working");
    expect(footer).toHaveAttribute("data-quiet", "true");
  });

  it("does NOT show quiet on a streaming turn that is not the in-flight turn", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "streaming",
        items: [],
      },
    ];
    // Agent is quiet, but the heartbeat is tracking a different turn — the
    // footer for agent-1 must stay "Working...".
    state.runtimes[CODEX_AGENT.id] = {
      ...state.runtimes[CODEX_AGENT.id]!,
      quiet_since: new Date().toISOString(),
      in_flight_turn_id: "some-other-turn",
    };

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    const footer = screen.getByTestId("turn-working");
    expect(footer).toHaveTextContent("Working");
    expect(footer).toHaveAttribute("data-quiet", "false");
  });

  it("flips Working… → No response → Working… across the live heartbeat timer", async () => {
    // End-to-end reactive wiring: the timer fires through the real listener
    // path, mutates runtime.quiet_since, and the footer re-renders — then
    // activity clears it. This is the seam pure-reducer tests can't cover.
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const state = await loadState();
      await state.registerAgent(CODEX_AGENT);

      render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

      fireTo(`agent:${CODEX_AGENT.id}`, {
        type: "turn_start",
        turn_id: "agent-1",
        message_id: "00000000-0000-7000-8000-0000000000e1",
        send_id: "00000000-0000-7000-8000-0000000000e1",
        started_at: "2026-05-16T00:00:00Z",
      });
      await tick();
      expect(screen.getByTestId("turn-working")).toHaveTextContent("Working");

      // Past the silence threshold → the quiet counter appears.
      vi.advanceTimersByTime(HEARTBEAT_TIMEOUT_MS + 1000);
      await tick();
      expect(screen.getByTestId("turn-working")).toHaveTextContent("No response");
      expect(screen.getByTestId("turn-working")).toHaveAttribute("data-quiet", "true");
      // The word swaps and the number swaps (elapsed → silence counter); the
      // dots are unchanged. Exactly one number on screen.
      expect(screen.getByTestId("turn-quiet-elapsed")).toBeInTheDocument();
      expect(screen.queryByTestId("turn-elapsed")).toBeNull();
      expect(screen.getByTestId("turn-working").querySelector(".loading-dots")).not.toBeNull();

      // Activity resumes → back to Working...
      fireTo(`agent:${CODEX_AGENT.id}`, {
        type: "content_chunk",
        turn_id: "agent-1",
        kind: "text",
        text: "hi",
      });
      await tick();
      expect(screen.getByTestId("turn-working")).toHaveTextContent("Working");
      expect(screen.getByTestId("turn-working")).toHaveAttribute("data-quiet", "false");
    } finally {
      vi.useRealTimers();
    }
  });

  it("names the open background work instead of 'No response' while a task is open", async () => {
    // A Claude turn waiting on a sub-agent goes silent for minutes. With a
    // task open the footer says what the task is doing, not "No response";
    // once every task has ended, silence reads as "No response" again.
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const state = await loadState();
      await state.registerAgent(CLAUDE_AGENT);

      render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

      const channel = `agent:${CLAUDE_AGENT.id}`;
      fireTo(channel, {
        type: "turn_start",
        turn_id: "agent-1",
        message_id: "00000000-0000-7000-8000-0000000000e2",
        send_id: "00000000-0000-7000-8000-0000000000e2",
        started_at: "2026-05-16T00:00:00Z",
      });
      fireTo(channel, {
        type: "task_started",
        turn_id: "agent-1",
        task_id: "a1",
        description: "Review the parser",
      });
      await tick();
      expect(screen.getByTestId("turn-working")).toHaveTextContent("Working");

      vi.advanceTimersByTime(HEARTBEAT_TIMEOUT_MS + 1000);
      await tick();
      const footer = screen.getByTestId("turn-working");
      expect(footer).toHaveTextContent("Background: Review the parser (1)");
      expect(footer).not.toHaveTextContent("No response");
      expect(footer).not.toHaveClass("text-warning");
      // How long the agent has been silent stays on screen: a task left
      // running cannot show whether the agent itself has hung.
      expect(screen.getByTestId("turn-quiet-elapsed")).toBeInTheDocument();

      // Progress is a sign of life; silent again, the footer names it.
      fireTo(channel, {
        type: "task_progress",
        turn_id: "agent-1",
        task_id: "a1",
        activity: "Running Sleep for 45 seconds",
      });
      await tick();
      expect(screen.getByTestId("turn-working")).toHaveTextContent("Working");
      vi.advanceTimersByTime(HEARTBEAT_TIMEOUT_MS + 1000);
      await tick();
      expect(screen.getByTestId("turn-working")).toHaveTextContent(
        "Background: Running Sleep for 45 seconds (1)",
      );

      // A second task counts, and is the latest thing to have happened.
      fireTo(channel, {
        type: "task_started",
        turn_id: "agent-1",
        task_id: "b2",
        description: "Sleep for 45 seconds",
      });
      vi.advanceTimersByTime(HEARTBEAT_TIMEOUT_MS + 1000);
      await tick();
      expect(screen.getByTestId("turn-working")).toHaveTextContent(
        "Background: Sleep for 45 seconds (2)",
      );

      for (const task_id of ["a1", "b2"]) {
        fireTo(channel, { type: "task_ended", turn_id: "agent-1", task_id });
      }
      vi.advanceTimersByTime(HEARTBEAT_TIMEOUT_MS + 1000);
      await tick();
      expect(screen.getByTestId("turn-working")).toHaveTextContent("No response");
      expect(screen.queryByTestId("turn-background")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("names a quiet sub-agent the agent is waiting on, and calls it background once its call returns", async () => {
    // A task whose starting tool call is still running is a sub-agent the
    // agent waits on: "Sub-agent: …". If the call returns while the task
    // runs on, the task is background work.
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const state = await loadState();
      await state.registerAgent(CLAUDE_AGENT);

      render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

      const channel = `agent:${CLAUDE_AGENT.id}`;
      fireTo(channel, {
        type: "turn_start",
        turn_id: "agent-1",
        message_id: "00000000-0000-7000-8000-0000000000e3",
        send_id: "00000000-0000-7000-8000-0000000000e3",
        started_at: "2026-05-16T00:00:00Z",
      });
      fireTo(channel, {
        type: "tool_started",
        turn_id: "agent-1",
        tool_use_id: "toolu_A",
        kind: "builtin",
        name: "Agent",
        input: {},
        facet: { facet_kind: "other" },
      });
      fireTo(channel, {
        type: "task_started",
        turn_id: "agent-1",
        task_id: "a1",
        description: "Review the parser",
        tool_use_id: "toolu_A",
      });
      fireTo(channel, {
        type: "task_progress",
        turn_id: "agent-1",
        task_id: "a1",
        activity: "Running cargo test",
      });

      vi.advanceTimersByTime(HEARTBEAT_TIMEOUT_MS + 1000);
      await tick();
      const footer = screen.getByTestId("turn-working");
      expect(footer).toHaveTextContent("Sub-agent: Running cargo test (1)");
      expect(footer).not.toHaveTextContent("Background");
      expect(footer).not.toHaveClass("text-warning");
      expect(screen.getByTestId("turn-quiet-elapsed")).toBeInTheDocument();

      fireTo(channel, {
        type: "tool_completed",
        turn_id: "agent-1",
        tool_use_id: "toolu_A",
        output: "",
        is_error: false,
      });
      vi.advanceTimersByTime(HEARTBEAT_TIMEOUT_MS + 1000);
      await tick();
      expect(screen.getByTestId("turn-working")).toHaveTextContent(
        "Background: Running cargo test (1)",
      );
    } finally {
      vi.useRealTimers();
    }
  });

  it("live-streams an in-progress turn into the unified view", async () => {
    // Real listener path: register, fire turn_start, content_chunk, etc.
    // through the captured callback. The reducer + state-module + Svelte
    // reactivity should drive the rendered DOM.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "hello",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: " world",
    });

    // State updates synchronously; Svelte's render flush is async — use
    // waitFor for the DOM assertion.
    expect(state.transcripts[CLAUDE_AGENT.id]?.length).toBe(1);
    await waitFor(() => {
      expect(screen.getByTestId("turn")).toHaveTextContent("hello");
    });
    expect(screen.queryByText("streaming…")).toBeNull();
    expect(screen.getByTestId("turn")).toHaveTextContent("hello");
    expect(screen.getByTestId("turn")).toHaveTextContent("world");
    expect(screen.getByTestId("turn-working")).toHaveTextContent("Working");
  });

  it("shows a live cancel control for a streaming standalone turn (send-scoped)", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-1",
        started_at: "2026-05-16T00:00:00Z",
        status: "streaming",
        items: [{ item_kind: "text", kind: "text", text: "working" }],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    // Cancel is send-scoped (TOCTOU-safe), not turn-scoped: it targets the
    // turn's send_id, so a turn that completes mid-click can't be mis-cancelled.
    await fireEvent.click(screen.getByTestId("turn-live-control"));
    expect(invokeMock).toHaveBeenCalledWith(
      "cancel_send",
      expect.objectContaining({ sendId: "send-1", recipients: [CLAUDE_AGENT.id] }),
    );
  });

  it("shows a ticking elapsed counter on a running turn, deterministic under an injected clock", async () => {
    vi.useFakeTimers();
    try {
      vi.setSystemTime(new Date("2026-05-16T00:01:14Z"));
      const state = await loadState();
      await state.registerAgent(CODEX_AGENT);
      state.transcripts[CODEX_AGENT.id] = [
        {
          role: "agent",
          turn_id: "agent-1",
          agent_id: CODEX_AGENT.id,
          started_at: "2026-05-16T00:00:00Z",
          status: "streaming",
          items: [],
        },
      ];

      render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

      const footer = screen.getByTestId("turn-working");
      expect(screen.getByTestId("turn-elapsed")).toHaveTextContent("1m 14s");
      expect(footer.querySelector(".loading-dots")).not.toBeNull();
      // The ticking number must not be announced by assistive tech: it sits
      // outside any aria-live region (state transitions announce, not seconds).
      expect(screen.getByTestId("turn-elapsed").closest("[aria-live]")).toBeNull();

      vi.advanceTimersByTime(2000);
      await tick();
      expect(screen.getByTestId("turn-elapsed")).toHaveTextContent("1m 16s");
    } finally {
      vi.useRealTimers();
    }
  });

  it("renders no live footer and no dots on a completed turn", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:02:14Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "done" }],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    expect(screen.queryByTestId("turn-working")).toBeNull();
    expect(screen.queryByTestId("turn-elapsed")).toBeNull();
    expect(document.querySelector(".loading-dots")).toBeNull();
  });

  it("shows a queued… indicator + cancel for a queued single-recipient send", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    // A dispatched-but-not-started send: optimistic user turn + pending entry,
    // backend-accepted (message_id recorded) but no turn_start yet (queued
    // behind some other work).
    state.dispatchUserTurn(
      CLAUDE_AGENT.id,
      "user-1",
      "later",
      [],
      "send-q",
      "2026-05-16T00:00:00Z",
    );
    state.recordSendAccepted(CLAUDE_AGENT.id, "user-1", "msg-q");

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("turn-queued")).toHaveTextContent("Queued");
    // Dots + label only — a queued send is not a turn yet, so no number.
    expect(screen.getByTestId("turn-queued").querySelector(".loading-dots")).not.toBeNull();
    expect(screen.getByTestId("turn-queued").textContent).not.toMatch(/\d/);
    // The cancel control targets the queued send (send-scoped).
    await fireEvent.click(screen.getByTestId("turn-live-control"));
    expect(invokeMock).toHaveBeenCalledWith(
      "cancel_send",
      expect.objectContaining({ sendId: "send-q", recipients: [CLAUDE_AGENT.id] }),
    );
  });

  it("hides the live cancel control for a streaming turn with no send_id", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "streaming",
        items: [{ item_kind: "text", kind: "text", text: "working" }],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("turn-live-control")).toBeNull();
  });

  it("renders failed turn with error message", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        ended_at: "2026-05-16T00:00:01Z",
        status: "failed",
        items: [],
        error: "rate limited",
        error_kind: "harness_error",
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("turn-error")).toHaveTextContent("rate limited");
  });
});

describe("UnifiedTranscript — fan-out groups", () => {
  function seedFanout(
    state: Awaited<ReturnType<typeof loadState>>,
    aliceResponse: {
      status: "streaming" | "complete" | "failed";
      text?: string;
      model?: string;
      effort?: string;
    } | null,
    bobResponse: {
      status: "streaming" | "complete" | "failed";
      text?: string;
      model?: string;
      effort?: string;
    } | null,
  ): void {
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-alice",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      ...(aliceResponse
        ? [
            {
              role: "agent" as const,
              turn_id: "a-alice",
              agent_id: CLAUDE_AGENT.id,
              send_id: SEND_1,
              started_at: "2026-05-16T00:00:01Z",
              status: aliceResponse.status,
              items: aliceResponse.text
                ? [{ item_kind: "text" as const, kind: "text" as const, text: aliceResponse.text }]
                : [],
              model: aliceResponse.model,
              effort: aliceResponse.effort,
            },
          ]
        : []),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-bob",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      ...(bobResponse
        ? [
            {
              role: "agent" as const,
              turn_id: "a-bob",
              agent_id: CODEX_AGENT.id,
              send_id: SEND_1,
              started_at: "2026-05-16T00:00:02Z",
              status: bobResponse.status,
              items: bobResponse.text
                ? [{ item_kind: "text" as const, kind: "text" as const, text: bobResponse.text }]
                : [],
              model: bobResponse.model,
              effort: bobResponse.effort,
            },
          ]
        : []),
    ];
  }

  it("renders one group with the user message once and a column per recipient", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    seedFanout(
      state,
      { status: "complete", text: "alice reply" },
      { status: "complete", text: "bob reply" },
    );

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    expect(screen.getByTestId("fanout-group")).toBeInTheDocument();
    // The user's message renders once at the group head — exactly one
    // user-role turn in the group. The "User" label is gone by design
    // (the user-role is implicit); recipients are conveyed by columns.
    const userTurns = screen
      .getAllByTestId("turn")
      .filter((el) => el.getAttribute("data-role") === "user");
    expect(userTurns).toHaveLength(1);
    // One column per recipient, in recipient order, each with its response.
    const columns = screen.getAllByTestId("fanout-column");
    expect(columns).toHaveLength(2);
    expect(columns[0]).toHaveAttribute("data-agent-id", CLAUDE_AGENT.id);
    expect(columns[0]).toHaveTextContent("alice reply");
    expect(columns[1]).toHaveAttribute("data-agent-id", CODEX_AGENT.id);
    expect(columns[1]).toHaveTextContent("bob reply");
  });

  it("renders each fan-out column's own model and effort in the footer", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    seedFanout(
      state,
      { status: "complete", text: "alice reply", model: "claude-opus-4-8" },
      { status: "complete", text: "bob reply", model: "gpt-5.5", effort: "high" },
    );

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const columns = screen.getAllByTestId("fanout-column");
    expect(columns[0]).toHaveTextContent("claude-opus-4-8");
    expect(columns[0]!.querySelector('[data-testid="message-model"]')).toHaveTextContent(
      "claude-opus-4-8",
    );
    expect(columns[1]!.querySelector('[data-testid="message-model"]')).toHaveTextContent(
      "gpt-5.5 (high)",
    );
  });

  it("hides the model and effort footer only in the cancelled fan-out column", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    seedFanout(
      state,
      { status: "complete", text: "alice reply", model: "claude-opus-5", effort: "high" },
      { status: "complete", text: "bob reply", model: "gpt-5.5", effort: "high" },
    );

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT, CODEX_AGENT],
        overlay: [
          {
            kind: "outcome",
            turn_id: "o-alice",
            send_id: SEND_1,
            agent_id: CLAUDE_AGENT.id,
            status: "cancelled",
            reason: null,
            at: "2026-05-16T00:00:05Z",
          },
        ],
      },
    });

    const [alice, bob] = screen.getAllByTestId("fanout-column");
    expect(within(alice!).getByTestId("outcome-cancelled")).toBeInTheDocument();
    expect(within(bob!).getByTestId("message-model")).toHaveTextContent("gpt-5.5 (high)");
    expect(within(alice!).queryByTestId("message-model")).toBeNull();
  });

  it("withholds a fan-out column's model and effort when that recipient failed", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // `columnEffort` routes through `effortOf` for the same reason the single-turn
    // footer does — without it a failed column renders a bare level with no model
    // beside it, since `columnModel` suppresses the model on a non-complete turn.
    seedFanout(
      state,
      { status: "complete", text: "alice reply", model: "claude-opus-5", effort: "high" },
      { status: "failed", text: "bob partial", model: "gpt-5.5", effort: "high" },
    );

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const columns = screen.getAllByTestId("fanout-column");
    expect(columns[0]!.querySelector('[data-testid="message-model"]')).toHaveTextContent(
      "claude-opus-5 (high)",
    );
    expect(columns[1]!.querySelector('[data-testid="message-model"]')).toBeNull();
  });

  it("shows a queued indicator for a recipient with no response yet", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // Alice responded; bob is still queued (busy agent).
    seedFanout(state, { status: "complete", text: "alice reply" }, null);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    expect(screen.getByTestId("fanout-queued")).toHaveTextContent("Queued");
    const columns = screen.getAllByTestId("fanout-column");
    expect(columns[1]).toHaveAttribute("data-state", "queued");
  });

  it("offers per-recipient cancel controls only for live columns", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // Alice streaming, bob queued → group is live.
    seedFanout(state, { status: "streaming", text: "thinking" }, null);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const queuedCancel = screen.getByTestId("fanout-card-cancel");
    const streamingCancel = screen.getByTestId("turn-live-control");
    expect(screen.getByTestId("turn-working")).toHaveTextContent("Working");
    await fireEvent.click(queuedCancel);
    expect(invokeMock).toHaveBeenCalledWith(
      "cancel_send",
      expect.objectContaining({ sendId: SEND_1 }),
    );
    const call = invokeMock.mock.calls.find(([c]) => c === "cancel_send");
    expect((call?.[1] as { recipients: string[] }).recipients).toEqual([CODEX_AGENT.id]);

    invokeMock.mockClear();
    await fireEvent.click(streamingCancel);
    expect(invokeMock).toHaveBeenCalledWith(
      "cancel_send",
      expect.objectContaining({ sendId: SEND_1, recipients: [CLAUDE_AGENT.id] }),
    );
  });

  it("hides per-recipient cancel controls once every recipient has settled", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    seedFanout(state, { status: "complete", text: "a" }, { status: "complete", text: "b" });

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    expect(screen.queryByTestId("fanout-card-cancel")).toBeNull();
  });

  // A turn cancelled after it produced output reopens with its partial content
  // and, for Claude, a `streaming` disk status (no terminal stop_reason). The
  // journal's cancelled Outcome marker is authoritative: the column reads
  // `cancelled` and shows none of the live affordances a `streaming` turn would
  // otherwise render (no "Working…", no live cancel button).
  it("reads a reopened cancelled-mid-turn column as cancelled with no live affordances", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // Alice cancelled after partial output (disk `streaming`); bob completed.
    seedFanout(
      state,
      { status: "streaming", text: "partial work" },
      { status: "complete", text: "bob reply" },
    );

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT, CODEX_AGENT],
        overlay: [
          {
            kind: "outcome",
            turn_id: "o-alice",
            send_id: SEND_1,
            agent_id: CLAUDE_AGENT.id,
            status: "cancelled",
            reason: null,
            at: "2026-05-16T00:00:05Z",
          },
        ],
      },
    });

    const columns = screen.getAllByTestId("fanout-column");
    expect(columns[0]).toHaveAttribute("data-agent-id", CLAUDE_AGENT.id);
    expect(columns[0]).toHaveAttribute("data-state", "cancelled");
    // Partial content is preserved (reopen mirrors live), labelled cancelled…
    expect(columns[0]).toHaveTextContent("partial work");
    expect(screen.getByTestId("outcome-cancelled")).toBeInTheDocument();
    // …and the dead turn shows no live spinner or live cancel control.
    expect(screen.queryByTestId("turn-working")).toBeNull();
    expect(screen.queryByTestId("turn-live-control")).toBeNull();
    expect(screen.queryByTestId("fanout-card-cancel")).toBeNull();
  });

  it("renders a collapsed column's status chip last — after the indicator and body", async () => {
    // Consistency with the expanded view: the terminal status (cancelled/failed)
    // belongs on the LAST line, after the `n tool calls` indicator and the body —
    // not stacked on top of the indicator (the prior collapsed-only order).
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-alice",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "a-alice",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:01Z",
        status: "streaming", // cancelled-mid on disk; the marker below is authoritative
        items: [
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "t1",
            kind: "builtin",
            name: "Bash",
            input: { command: "x" },
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
            output: "ok",
          },
          { item_kind: "text", kind: "text", text: "partial work" },
        ],
      },
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-bob",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "a-bob",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:02Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "bob reply" }],
      },
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT, CODEX_AGENT],
        overlay: [
          {
            kind: "outcome",
            turn_id: "o-alice",
            send_id: SEND_1,
            agent_id: CLAUDE_AGENT.id,
            status: "cancelled",
            reason: null,
            at: "2026-05-16T00:00:05Z",
          },
        ],
      },
    });

    const column = screen.getAllByTestId("fanout-column")[0]!;
    await fireEvent.click(within(column).getByTestId("turn-preview-toggle"));
    const indicator = within(column).getByTestId("hidden-items-indicator");
    const chip = within(column).getByTestId("outcome-cancelled");
    // The chip follows the indicator in document order (it's last, not first).
    expect(indicator.compareDocumentPosition(chip) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    // …and it follows the body text too.
    const body = within(column).getByText("partial work");
    expect(body.compareDocumentPosition(chip) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  // Codex/Antigravity persist a cancelled-mid turn as `failed`, not
  // `streaming`. The cancelled marker still wins, so the column reads cancelled
  // rather than the mislabelled "failed" the bare disk status would give.
  it("reads a reopened cancelled column cancelled even when the disk turn is failed", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // The cancelled-mid recipient is the Codex agent — Codex (like
    // Antigravity) persists a killed turn as `failed`, so this is the harness
    // shape where the marker must override a `failed` disk status.
    seedFanout(
      state,
      { status: "complete", text: "alice reply" },
      { status: "failed", text: "partial work" },
    );

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT, CODEX_AGENT],
        overlay: [
          {
            kind: "outcome",
            turn_id: "o-bob",
            send_id: SEND_1,
            agent_id: CODEX_AGENT.id,
            status: "cancelled",
            reason: null,
            at: "2026-05-16T00:00:05Z",
          },
        ],
      },
    });

    const columns = screen.getAllByTestId("fanout-column");
    expect(columns[1]).toHaveAttribute("data-agent-id", CODEX_AGENT.id);
    expect(columns[1]).toHaveAttribute("data-state", "cancelled");
    expect(screen.getByTestId("outcome-cancelled")).toBeInTheDocument();
    expect(screen.queryByTestId("outcome-failed")).toBeNull();
    // The marker is authoritative: the turn's own "failed" status chip is
    // suppressed so it doesn't contradict the "cancelled" marker.
    expect(columns[1]).not.toHaveTextContent(/failed/i);
  });

  // A genuinely failed turn keeps its failed marker and its reason — the marker
  // is authoritative but not suppressed, so failure detail still surfaces.
  it("preserves a failed marker's reason on a reopened failed-mid-turn column", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    seedFanout(
      state,
      { status: "failed", text: "partial work" },
      { status: "complete", text: "bob reply" },
    );

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT, CODEX_AGENT],
        overlay: [
          {
            kind: "outcome",
            turn_id: "o-alice",
            send_id: SEND_1,
            agent_id: CLAUDE_AGENT.id,
            status: "failed",
            reason: "process exited 1",
            at: "2026-05-16T00:00:05Z",
          },
        ],
      },
    });

    const columns = screen.getAllByTestId("fanout-column");
    expect(columns[0]).toHaveAttribute("data-state", "failed");
    expect(screen.getByTestId("outcome-failed")).toBeInTheDocument();
    expect(columns[0]).toHaveTextContent("process exited 1");
  });

  it("renders a single-recipient send as a normal row, not a fan-out group", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "solo",
      },
      {
        role: "agent",
        turn_id: "a-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "ok" }],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("fanout-group")).toBeNull();
    expect(screen.getAllByTestId("turn")).toHaveLength(2);
  });
});

describe("UnifiedTranscript — standalone cancelled turns", () => {
  // The single-recipient (non-fan-out) analog of the fan-out column fixes: a
  // cancelled-mid turn reopens as a standalone agent row plus a sibling
  // cancelled outcome marker. The marker is authoritative, so the dead turn must
  // not show the live "Working…" footer (Claude persists cancelled-mid as
  // `streaming`) and, for harnesses that persist it as `failed`, must not show a
  // contradictory `failed` chip beside the `cancelled` marker.
  function seedSolo(
    state: Awaited<ReturnType<typeof loadState>>,
    agent: AgentRecord,
    reply: Pick<Extract<Turn, { role: "agent" }>, "status" | "model" | "effort">,
  ): void {
    state.transcripts[agent.id] = [
      {
        role: "user",
        turn_id: "u-1",
        agent_id: agent.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "do it",
      },
      {
        role: "agent",
        turn_id: "a-1",
        agent_id: agent.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:01Z",
        ...reply,
        items: [{ item_kind: "text", kind: "text", text: "partial work" }],
      },
    ];
  }

  function cancelledOverlay(agent: AgentRecord): ConversationItem[] {
    return [
      {
        kind: "outcome",
        turn_id: "o-1",
        send_id: SEND_1,
        agent_id: agent.id,
        status: "cancelled",
        reason: null,
        at: "2026-05-16T00:00:05Z",
      },
    ];
  }

  it("shows no phantom live footer on a reopened streaming-on-disk cancelled turn", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedSolo(state, CLAUDE_AGENT, { status: "streaming" });

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT],
        overlay: cancelledOverlay(CLAUDE_AGENT),
      },
    });

    expect(screen.queryByTestId("fanout-group")).toBeNull();
    expect(screen.getByText("partial work")).toBeInTheDocument();
    expect(screen.getByTestId("outcome-cancelled")).toBeInTheDocument();
    // The dead turn shows no live spinner and no live cancel control.
    expect(screen.queryByTestId("turn-working")).toBeNull();
    expect(screen.queryByTestId("turn-live-control")).toBeNull();
  });

  it("shows no contradictory failed chip on a reopened failed-on-disk cancelled turn", async () => {
    const state = await loadState();
    const ws = await import("$lib/state/workspace.svelte");
    const conversation = stoppedAntigravityReply as ProjectConversation;
    const promptItem = conversation.items[0];
    const agentId = promptItem?.kind === "user_message" ? promptItem.agent_ids[0] : undefined;
    if (agentId === undefined) throw new Error("expected a journal prompt with an agent");
    const agent: AgentRecord = {
      ...CLAUDE_AGENT,
      id: agentId,
      harness: "antigravity",
    };
    await state.registerAgent(agent);
    ws.agentsByProject[PROJECT_ID] = [agent];
    invokeMock.mockImplementation(async (cmd: string) =>
      cmd === "load_project_conversation" ? conversation : null,
    );
    await ws.hydrateProject(PROJECT_ID);

    const { container } = render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [agent],
        overlay: ws.conversations[PROJECT_ID]?.items,
      },
    });

    const prompt = screen.getByText(
      "Without using any tools, write a 700-word essay about rivers.",
    );
    const reply = screen.getByText(
      "Rivers are the arteries of the planet, carrying water, sediment, and nutrients f",
    );
    const cancelled = screen.getByTestId("outcome-cancelled");
    const agentTurn = reply.closest('[data-testid="turn"]');
    expect([
      ...container.querySelectorAll('[data-testid="turn"], [data-testid="turn-outcome"]'),
    ]).toEqual([
      prompt.closest('[data-testid="turn"]'),
      agentTurn,
      cancelled.closest('[data-testid="turn-outcome"]'),
    ]);
    expect(cancelled).toBeInTheDocument();
    expect(screen.queryByTestId("outcome-failed")).toBeNull();
    expect(agentTurn).not.toHaveTextContent(/failed/i);
    expect(screen.queryByTestId("message-model")).toBeNull();

    await fireEvent.click(screen.getByTestId("thinking-row"));
    expect(screen.getByTestId("thinking-body")).toHaveTextContent(
      /^Request specifies avoiding external tools and generating an$/,
    );
  });

  it.each(["cancelled", "failed"] as const)(
    "hides the standalone model and effort footer with a %s marker",
    async (status) => {
      const state = await loadState();
      await state.registerAgent(CLAUDE_AGENT);
      seedSolo(state, CLAUDE_AGENT, { status: "complete", model: "claude-opus-5", effort: "high" });

      render(UnifiedTranscript, {
        props: {
          projectId: PROJECT_ID,
          agents: [CLAUDE_AGENT],
          overlay: [
            {
              kind: "outcome",
              turn_id: "o-1",
              send_id: SEND_1,
              agent_id: CLAUDE_AGENT.id,
              status,
              reason: status === "failed" ? "process exited 1" : null,
              at: "2026-05-16T00:00:05Z",
            },
          ],
        },
      });

      expect(screen.getByText("partial work")).toBeInTheDocument();
      expect(screen.getByTestId(`outcome-${status}`)).toBeInTheDocument();
      expect(screen.queryByTestId("message-model")).toBeNull();
    },
  );

  it("hides the completed reply's footer when a cancelled marker arrives after mount", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedSolo(state, CLAUDE_AGENT, { status: "complete", model: "claude-opus-5", effort: "high" });

    const props = { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] };
    const { rerender } = render(UnifiedTranscript, { props });
    await tick();
    expect(screen.getByTestId("message-model")).toHaveTextContent("claude-opus-5 (high)");
    expect(screen.queryByTestId("outcome-cancelled")).toBeNull();

    await rerender({ ...props, overlay: cancelledOverlay(CLAUDE_AGENT) });
    await tick();
    expect(screen.getByText("partial work")).toBeInTheDocument();
    expect(screen.getByTestId("outcome-cancelled")).toBeInTheDocument();
    expect(screen.queryByTestId("message-model")).toBeNull();
  });

  it("keeps the model and effort footer when the marker belongs to another send", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedSolo(state, CLAUDE_AGENT, { status: "complete", model: "claude-opus-5", effort: "high" });
    const otherSend = "00000000-0000-7000-8000-0000000000d2";

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT],
        overlay: [
          {
            kind: "user_message",
            id: otherSend,
            send_id: otherSend,
            agent_ids: [CLAUDE_AGENT.id],
            text: "second prompt",
            at: "2026-05-16T00:00:04Z",
          },
          {
            kind: "outcome",
            turn_id: "o-2",
            send_id: otherSend,
            agent_id: CLAUDE_AGENT.id,
            status: "cancelled",
            reason: null,
            at: "2026-05-16T00:00:05Z",
          },
        ],
      },
    });

    expect(screen.getByTestId("outcome-cancelled")).toBeInTheDocument();
    expect(screen.getByTestId("message-model")).toHaveTextContent("claude-opus-5 (high)");
  });
});

describe("UnifiedTranscript — markdown rendering", () => {
  it("renders agent text as markdown with tool calls interleaved between segments", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-md",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [
          { item_kind: "text", kind: "text", text: "Running **before** the tool" },
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "tool-1",
            kind: "builtin",
            name: "Bash",
            input: { command: "echo hi" },
            output: "hi\n",
            is_error: false,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
          { item_kind: "text", kind: "text", text: "Done with `code` after" },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const turn = screen.getByTestId("turn");
    // Both text segments are formatted (not raw markdown).
    expect(turn.querySelector("strong")).toHaveTextContent("before");
    expect(turn.querySelector("code")).toHaveTextContent("code");
    // The tool box still renders *between* the two markdown segments — assert the
    // DOM order is [markdown, tool, markdown].
    const sequence = Array.from(
      turn.querySelectorAll(".markdown-body, [data-testid='turn-tool']"),
    ).map((el) => (el.getAttribute("data-testid") === "turn-tool" ? "tool" : "md"));
    expect(sequence).toEqual(["md", "tool", "md"]);
  });

  it("renders a user message as markdown", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-md",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        text: "# Heading\n\nwith **bold**",
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const turn = screen.getByTestId("turn");
    expect(turn.querySelector("h1")).toHaveTextContent("Heading");
    expect(turn.querySelector("strong")).toHaveTextContent("bold");
  });

  it("renders markdown in each fan-out column", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-a",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "a-a",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "**alice**" }],
      },
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-b",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "a-b",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:02Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "**bob**" }],
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const columns = screen.getAllByTestId("fanout-column");
    expect(columns[0]!.querySelector("strong")).toHaveTextContent("alice");
    expect(columns[1]!.querySelector("strong")).toHaveTextContent("bob");
  });

  it("renders streaming markdown without throwing on an intermediate partial fence", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    // Unclosed fence — marked renders a partial code block; must not throw.
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "```rust\nlet x =",
    });
    await waitFor(() => {
      expect(screen.getByTestId("turn").querySelector("pre")).not.toBeNull();
    });
    // Closing chunk completes the block.
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: " 1;\n```",
    });
    await waitFor(() => {
      expect(screen.getByTestId("turn")).toHaveTextContent("let x = 1;");
    });
  });

  it("never auto-scrolls the empty state; the first rows re-pin to the bottom", async () => {
    // A taller-than-viewport onboarding block must mount reading from the
    // top — the bottom-pin contract is for conversations, and the empty state
    // isn't one. Once the first rows arrive the chat contract takes over:
    // pin to the newest message regardless of prior scroll position.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], showOnboarding: true },
    });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 2000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    // Let mount effects flush: the empty state must not have been scrolled.
    await tick();
    expect(container.scrollTop).toBe(0);

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "hello",
    });

    await waitFor(() => {
      expect(container.scrollTop).toBe(2000);
    });
  });

  it("keeps the view pinned to the bottom as streaming text grows", async () => {
    // jsdom does no layout (scrollHeight/clientHeight are 0), so stub the
    // dimensions and assert the wiring: a content_chunk into an existing turn
    // grows item.text.length → scrollSignal changes → the pin effect re-assigns
    // scrollTop to the bottom. This guards the streaming-growth → re-pin chain;
    // the real height-jump-after-paint behavior is verified manually.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "hello",
    });
    // Growing the same turn's text (not adding a row) exercises the
    // item.text.length term of scrollSignal specifically.
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: " world, more streaming content arrives",
    });

    await waitFor(() => {
      expect(container.scrollTop).toBe(1000);
    });
  });

  it("holds the user's position when scrolled up instead of yanking to the bottom", async () => {
    // Same jsdom-stub approach: a content change while the user is scrolled up
    // should keep their distance from the bottom constant (no jump), rather than
    // re-pinning to the bottom.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "first",
    });
    // Let the initial pin settle before simulating a user scroll.
    await waitFor(() => expect(container.scrollTop).toBe(1000));

    // User scrolls up 200px. Input is what makes it intent — a bare scroll
    // with no input is deliberately not an escape (see the module header).
    await fireEvent.wheel(container, { deltaY: -200 });
    container.scrollTop = 300;
    await fireEvent.scroll(container);

    // More content arrives and the document grows by 200px.
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1200 });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: " more arrives while reading history",
    });

    // Position held at 200px from the (new) bottom: 1200 - 500 - 200 = 500.
    await waitFor(() => {
      expect(container.scrollTop).toBe(500);
    });
  });

  it("does not unpin when a collapse clamps scrollTop (extent shrank)", async () => {
    // The browser clamps scrollTop down (and fires `scroll`) when content
    // shrinks on collapse — that must NOT be read as the user scrolling away,
    // or the next re-anchor jumps to a stale position. A downward-scrollTop
    // event whose scrollable extent SHRANK is a clamp, not the user.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 2000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "x",
    });
    await waitFor(() => expect(container.scrollTop).toBe(2000)); // pinned

    // Content collapses: the extent shrinks (2000 → 1000) and the browser clamps
    // scrollTop to the new bottom (maxScroll = 1000 - 500), firing `scroll`.
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1000 });
    container.scrollTop = 500;
    await fireEvent.scroll(container); // scrollTop dropped BUT extent shrank → clamp, not user

    // Still pinned: the next content change re-pins to the bottom.
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "y",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1000));
  });

  it("does not unpin when a viewport-growth resize clamps scrollTop", async () => {
    // Growing the viewport (window resize, pane divider) shrinks the scrollable
    // extent with scrollHeight UNCHANGED; the browser clamps scrollTop down and
    // fires `scroll`. Attribution must compare the extent (scrollHeight −
    // clientHeight), not scrollHeight — a height-only comparison would misread
    // this clamp as the user scrolling up and break auto-follow on resize.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "x",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1000)); // pinned

    // Viewport grows 500 → 800: extent shrinks to 200, scrollTop clamps to it.
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 800 });
    container.scrollTop = 200;
    await fireEvent.scroll(container); // scrollTop dropped BUT extent shrank → clamp, not user

    // Still pinned: the next content change re-pins to the bottom.
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "y",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1000));
  });

  it("a small wheel tick up unpins immediately, and the gap-hold's own write can't re-pin", async () => {
    // The core streaming-escape contract: unpinning keys on INPUT, not on
    // geometry, so a small upward wheel tick — still within the 32px re-pin
    // threshold — stops auto-follow the moment it arrives, before any chunk's
    // follow-write can interfere. The second act guards the snapshot
    // discipline: the gap-hold's own downward scrollTop write echoes a
    // `scroll` event, and because the write refreshed the snapshots that echo
    // computes a zero delta — without that, a just-unpinned view sitting <32px
    // from the bottom would be re-pinned by its own hold and slammed down on
    // the next chunk.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "streaming",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1000));

    // jsdom doesn't clamp our pin write (scrollTop = scrollHeight); emulate the
    // browser settling it onto the real bottom (maxScroll = 500) and echoing a
    // `scroll` — at the bottom this is inert either way.
    container.scrollTop = 500;
    await fireEvent.scroll(container);

    // One small wheel tick: 5px up — well inside the 32px threshold. Input
    // says user; must unpin NOW, in the wheel handler itself.
    await fireEvent.wheel(container, { deltaY: -5 });
    container.scrollTop = 495;
    await fireEvent.scroll(container);

    // A chunk grows the content: the view must hold the 5px gap (gap-hold →
    // (1200-500) - 5 = 695), not follow to the bottom.
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1200 });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: " grows",
    });
    await waitFor(() => expect(container.scrollTop).toBe(695));

    // The browser echoes the gap-hold's own write as a `scroll` event. Zero
    // delta against the refreshed snapshots → still unpinned.
    await fireEvent.scroll(container);

    // Next chunk: the gap must STILL hold ((1400-500) - 5 = 895, not 1400).
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1400 });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: " and grows again",
    });
    await waitFor(() => expect(container.scrollTop).toBe(895));
  });

  it("a sub-pixel wheel-driven drift is honored by the next gap-hold, not undone", async () => {
    // Matched downward movement — wheel input agreeing with the scroll's
    // direction — refreshes the stored gap at any magnitude, including
    // sub-pixel trackpad drifts. Without that, the next streamed chunk would
    // gap-hold to the stale pre-drift position and silently undo the user's
    // movement.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "streaming",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1000));

    // Unpin via wheel, 200px above the bottom.
    await fireEvent.wheel(container, { deltaY: -5 });
    container.scrollTop = 300;
    await fireEvent.scroll(container);

    // Drift 7.5px down through ten 0.75px wheel-driven events: each sample's
    // direction matches its pending input, so every one refreshes the gap.
    for (let i = 1; i <= 10; i++) {
      await fireEvent.wheel(container, { deltaY: 0.75 });
      container.scrollTop = 300 + i * 0.75;
      await fireEvent.scroll(container);
    }

    // The next chunk must hold the drifted gap (500 - 307.5 = 192.5), landing
    // at (1200-500) - 192.5 = 507.5 — not the stale pre-drift 500.
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1200 });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: " grows",
    });
    await waitFor(() => expect(container.scrollTop).toBe(507.5));
  });

  it("sending a message force-pins an unpinned reader", async () => {
    // Submitting a message is the user's explicit request to see the
    // response: wherever they had scrolled, the send snaps to the bottom and
    // engages auto-follow BEFORE the first chunk arrives — otherwise the
    // response streams in below the fold and following never starts.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "earlier response",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1000));

    // Reader wheels up to re-read: unpinned, view held.
    await fireEvent.wheel(container, { deltaY: -300 });
    container.scrollTop = 200;
    await fireEvent.scroll(container);

    // They send a new message, immediately followed by a coalesced send to a
    // different pane. This transcript must still observe its earlier recipient
    // sequence even though the project's latest send targets someone else.
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1100 });
    state.noteLocalSend(PROJECT_ID, "send-new", [CLAUDE_AGENT.id]);
    state.noteLocalSend(PROJECT_ID, "send-other-pane", [CODEX_AGENT.id]);
    state.dispatchUserTurn(
      CLAUDE_AGENT.id,
      "user-new",
      "follow up",
      [],
      "send-new",
      "2026-05-16T00:01:00Z",
    );
    await waitFor(() => expect(container.scrollTop).toBe(1100));

    // And the response streams: still following.
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1300 });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-2",
      message_id: "user-new",
      send_id: "send-new",
      started_at: "2026-05-16T00:01:01Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-2",
      kind: "text",
      text: "the answer",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1300));
  });

  it("a send in another project does not move this transcript", async () => {
    // A forward dispatches from a closure that can outlive a project switch,
    // so an unscoped send signal would force-pin whichever project the user
    // had moved on to.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "first",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1000));

    await fireEvent.wheel(container, { deltaY: -300 });
    container.scrollTop = 200;
    await fireEvent.scroll(container);

    state.noteLocalSend("some-other-project", "send-elsewhere", [CLAUDE_AGENT.id]);
    await tick();

    expect(container.scrollTop).toBe(200);
  });

  it("a same-project send to another transcript does not move this transcript", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    // Establish a rendered conversation and let the local-send effect adopt
    // the project's initial sequence before exercising recipient exclusion.
    fireTo(`agent:${CODEX_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CODEX_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "first",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1000));

    await fireEvent.wheel(container, { deltaY: -300 });
    container.scrollTop = 200;
    await fireEvent.scroll(container);

    state.noteLocalSend(PROJECT_ID, "send-other-pane", [CLAUDE_AGENT.id]);
    await tick();

    expect(container.scrollTop).toBe(200);
  });

  it("a genuine wheel-driven return to the bottom re-pins", async () => {
    // Re-pinning is the one place the 32px threshold still applies, and it
    // requires movement matching the user's input — programmatic writes are
    // excluded by the snapshot discipline, so only the user returning to the
    // bottom re-engages auto-follow.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const container = screen.getByTestId("unified-transcript");
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(container, "clientHeight", { configurable: true, value: 500 });

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: "turn-1",
      message_id: "msg-1",
      send_id: "msg-1",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: "first",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1000));

    // Wheel far up: unpinned.
    await fireEvent.wheel(container, { deltaY: -400 });
    container.scrollTop = 100;
    await fireEvent.scroll(container);

    // Wheel back down to 20px from the bottom: matched downward movement
    // within 32px → re-pin.
    await fireEvent.wheel(container, { deltaY: 380 });
    container.scrollTop = 480;
    await fireEvent.scroll(container);

    // New content follows to the bottom again.
    Object.defineProperty(container, "scrollHeight", { configurable: true, value: 1200 });
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "content_chunk",
      turn_id: "turn-1",
      kind: "text",
      text: " more",
    });
    await waitFor(() => expect(container.scrollTop).toBe(1200));
  });

  it("intercepts a link click, routes it to open_external_url, and prevents navigation", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-link",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "see [site](https://example.com)" }],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const link = screen.getByTestId("turn").querySelector("a");
    if (!link) throw new Error("expected a rendered link");
    invokeMock.mockClear();

    const notCancelled = await fireEvent.click(link);

    // Routed to the backend opener (which validates the scheme), not the webview.
    expect(invokeMock).toHaveBeenCalledWith("open_external_url", { url: "https://example.com" });
    expect(notCancelled).toBe(false);
  });
});

describe("UnifiedTranscript — per-message copy", () => {
  it("pins one user message immediately left of its copy action", async () => {
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "list_message_pins") return [];
      if (cmd === "set_message_pin") {
        return [{ key: `user:send:${SEND_1}`, pinned_at: "2026-08-07T12:00:00Z" }];
      }
      return null;
    });
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "keep this",
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const turn = screen.getByTestId("turn");
    // The pin control renders once pins have loaded.
    await waitFor(() => expect(turn.querySelector('[data-testid="message-pin"]')).not.toBeNull());
    const pin = turn.querySelector('[data-testid="message-pin"]');
    const copy = turn.querySelector('[data-testid="message-copy"]');
    if (!(pin instanceof HTMLButtonElement) || copy === null) {
      throw new Error("expected adjacent pin and copy actions");
    }
    expect(pin.compareDocumentPosition(copy) & Node.DOCUMENT_POSITION_FOLLOWING).not.toBe(0);
    expect(turn.querySelector('[data-testid="message-meta-actions"]')).toHaveClass("gap-0");
    expect(turn.querySelector('[data-testid="message-meta-details"]')).toHaveClass(
      "gap-2",
      "opacity-0",
      "group-has-[:focus-visible]:opacity-100",
      "group-hover:opacity-100",
    );
    expect(pin).not.toHaveClass("opacity-0");

    await fireEvent.click(pin);
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("set_message_pin", {
        projectId: PROJECT_ID,
        key: `user:send:${SEND_1}`,
        pinned: true,
      }),
    );
    expect(pin).toHaveAttribute("aria-pressed", "true");
  });

  it("copies a user message's text", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        text: "please do the thing",
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    copyTextMock.mockClear();

    const turn = screen.getByTestId("turn");
    const copy = turn.querySelector('[data-testid="message-copy"]');
    if (!copy) throw new Error("expected a copy button on the user message");
    await fireEvent.click(copy);

    expect(copyTextMock).toHaveBeenCalledWith("please do the thing");
  });

  it("copies an agent message's last answer block by default", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [
          { item_kind: "text", kind: "text", text: "Here is **step one**" },
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "tool-1",
            kind: "builtin",
            name: "Bash",
            input: { command: "echo hi" },
            output: "hi\n",
            is_error: false,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
          { item_kind: "text", kind: "text", text: "and step two." },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    copyTextMock.mockClear();

    const turn = screen.getByTestId("turn");
    const copy = turn.querySelector('[data-testid="message-copy"]');
    if (!copy) throw new Error("expected a copy button on the agent message");
    await fireEvent.click(copy);

    expect(copyTextMock).toHaveBeenCalledWith("and step two.");
  });

  it("copies full agent answer prose when that copy mode is selected", async () => {
    agentCopy.set("full_answer");
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [
          { item_kind: "text", kind: "text", text: "\nHere is **step one**\n\n" },
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "tool-1",
            kind: "builtin",
            name: "Bash",
            input: { command: "echo hi" },
            output: "hi\n",
            is_error: false,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
          { item_kind: "text", kind: "thinking", text: "private reasoning" },
          { item_kind: "text", kind: "text", text: "\nand step two.\n" },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    copyTextMock.mockClear();

    const turn = screen.getByTestId("turn");
    const copy = turn.querySelector('[data-testid="message-copy"]');
    if (!copy) throw new Error("expected a copy button on the agent message");
    await fireEvent.click(copy);

    // Prose segments joined with normalized spacing; tool output and reasoning are omitted.
    expect(copyTextMock).toHaveBeenCalledWith("Here is **step one**\n\nand step two.");
  });

  it("renders a thinking item as a distinct collapsed widget, separate from the answer", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-thinking",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [
          { item_kind: "text", kind: "thinking", text: "secret reasoning" },
          { item_kind: "text", kind: "text", text: "Final answer" },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    // Both render, via distinct containers.
    const thinking = screen.getByTestId("turn-thinking");
    expect(thinking).toBeInTheDocument();
    expect(screen.getByText("Final answer")).toBeInTheDocument();

    // Collapsed by default: no body until the user opens the row.
    expect(screen.queryByTestId("thinking-body")).toBeNull();
    await fireEvent.click(within(thinking).getByTestId("thinking-row"));

    // Reasoning lives in the thinking widget's body, not the answer container.
    expect(screen.getByTestId("thinking-body").textContent).toContain("secret reasoning");
    expect(thinking.textContent).not.toContain("Final answer");
    // The body renders through the muted Markdown variant so opened reasoning
    // reads as subordinate (the bare `.markdown-body` color matches the answer).
    expect(
      screen.getByTestId("thinking-body").querySelector(".markdown-body.markdown-thinking"),
    ).not.toBeNull();
  });

  it("excludes reasoning from the copied answer text", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-copy-thinking",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [
          { item_kind: "text", kind: "thinking", text: "secret reasoning" },
          { item_kind: "text", kind: "text", text: "Answer text" },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    copyTextMock.mockClear();

    const turn = screen.getByTestId("turn");
    const copy = turn.querySelector('[data-testid="message-copy"]');
    if (!copy) throw new Error("expected a copy button on the agent message");
    await fireEvent.click(copy);

    // Only the answer is copied; the reasoning is omitted.
    expect(copyTextMock).toHaveBeenCalledWith("Answer text");
  });

  it("shows a timestamp without a native title tooltip on each message", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T08:30:00Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "done" }],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const time = screen.getByTestId("turn").querySelector('[data-testid="message-time"]');
    if (!time) throw new Error("expected a timestamp on the message");
    expect(time).toHaveAttribute("datetime", "2026-05-16T08:30:00Z");
    expect(time).toHaveAccessibleName("2026-05-16T08:30:00Z");
    expect(time).not.toHaveAttribute("tabindex");
    expect(time).not.toHaveAttribute("title");
    expect(time.textContent?.trim()).not.toBe("");
  });

  it("shows no copy button on a tool-only agent turn", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        status: "complete",
        items: [
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "tool-1",
            kind: "builtin",
            name: "read_file",
            input: { file_path: "x" },
            output: "",
            is_error: false,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("turn").querySelector('[data-testid="message-copy"]')).toBeNull();
  });

  it("applies last-block copy mode to fan-out columns", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-claude",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "agent-claude",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        hydration_key: "fanout-message-claude",
        items: [
          { item_kind: "text", kind: "text", text: "first block" },
          { item_kind: "text", kind: "text", text: "final block" },
        ],
      },
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-codex",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "agent-codex",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "codex final" }],
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });
    copyTextMock.mockClear();

    const firstColumn = screen.getAllByTestId("fanout-column")[0]!;
    const copy = firstColumn.querySelector('[data-testid="message-copy"]');
    if (!copy) throw new Error("expected a copy button on the fan-out column");
    await fireEvent.click(copy);

    expect(copyTextMock).toHaveBeenCalledWith("final block");
  });

  it("copies all fan-out responses with agent labels", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-claude",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "agent-claude",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        hydration_key: "copy-all-message-claude",
        items: [
          { item_kind: "text", kind: "text", text: "first block" },
          { item_kind: "text", kind: "text", text: "alice final" },
        ],
      },
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-codex",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "agent-codex",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:02Z",
        status: "complete",
        hydration_key: "fanout-message-codex",
        items: [
          { item_kind: "text", kind: "thinking", text: "private reasoning" },
          { item_kind: "text", kind: "text", text: "bob final" },
        ],
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });
    copyTextMock.mockClear();

    const group = screen.getByTestId("fanout-group");
    // Pin controls render once pins have loaded.
    await waitFor(() => expect(within(group).getAllByTestId("message-pin")).toHaveLength(3));
    expect(
      within(screen.getByTestId("fanout-actions-footer")).queryByTestId("message-pin"),
    ).toBeNull();

    await fireEvent.click(screen.getByTestId("fanout-copy"));

    expect(copyTextMock).toHaveBeenCalledWith(
      'alice:\n\n"""\nalice final\n"""\n\nbob:\n\n"""\nbob final\n"""',
    );
  });

  it("omits queued recipients from fan-out copy", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-claude",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "agent-claude",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "alice only" }],
      },
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-codex",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });
    copyTextMock.mockClear();

    await fireEvent.click(screen.getByTestId("fanout-copy"));

    expect(copyTextMock).toHaveBeenCalledWith('alice:\n\n"""\nalice only\n"""');
  });

  it("hides fan-out copy when no recipient has answer prose", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-claude",
        agent_id: CLAUDE_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-codex",
        agent_id: CODEX_AGENT.id,
        send_id: SEND_1,
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    expect(screen.queryByTestId("fanout-copy")).toBeNull();
  });
});

describe("UnifiedTranscript — per-message cost + overage", () => {
  it("renders cost and the using-credits marker on an overage Claude turn", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [
          { item_kind: "text", kind: "text", text: "done" },
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "tool-1",
            kind: "builtin",
            name: "Read",
            input: {},
            output: "ok",
            is_error: false,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
        ],
        usage: { input_tokens: 10, output_tokens: 5, total_cost_usd: 0.0125 },
        spend: {
          real_spend: true,
          is_overage: true,
          overage_resets_at: "2026-05-16T12:00:00Z",
        },
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("message-cost")).toHaveTextContent("$0.0125");
    const overage = screen.getByTestId("message-overage");
    const toggle = screen.getByTestId("turn-preview-toggle");
    expect(overage).toBeInTheDocument();
    expect(overage).toHaveAttribute("tabindex", "0");
    expect(overage.compareDocumentPosition(toggle) & Node.DOCUMENT_POSITION_FOLLOWING).not.toBe(0);
    const nativeMatches = overage.matches.bind(overage);
    vi.spyOn(overage, "matches").mockImplementation((selector: string) =>
      selector === ":focus-visible" ? true : nativeMatches(selector),
    );

    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await fireEvent.focus(overage);
      await vi.advanceTimersByTimeAsync(1100);
      expect(screen.getByTestId("tooltip-content")).toHaveTextContent("window resets");
    } finally {
      vi.useRealTimers();
    }
  });

  it("renders neither cost nor marker on a normal-quota Claude turn", async () => {
    // Cost is present in usage but spend.real_spend is false (notional cost,
    // not actual spend) → the message shows nothing cost-related.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "done" }],
        usage: { input_tokens: 10, output_tokens: 5, total_cost_usd: 0.0125 },
        spend: { real_spend: false, is_overage: false },
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("message-cost")).toBeNull();
    expect(screen.queryByTestId("message-overage")).toBeNull();
  });

  it("renders no cost on a Codex turn (no spend signal)", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "done" }],
        usage: { input_tokens: 10, output_tokens: 5 },
        // No `spend` — Codex carries no real-spend attribution.
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    expect(screen.queryByTestId("message-cost")).toBeNull();
    expect(screen.queryByTestId("message-overage")).toBeNull();
  });
});

describe("UnifiedTranscript hydration failures", () => {
  it("renders the project-load-failed block with Retry + Details and the verbatim error", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const onRetryLoad = vi.fn();

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT],
        loadStatus: "failed",
        loadError: "journal read failed at /work/journal.jsonl",
        onRetryLoad,
      },
    });

    expect(screen.getByTestId("transcript-load-failed")).toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("transcript-load-failed-retry"));
    expect(onRetryLoad).toHaveBeenCalledTimes(1);

    // Details opens the dialog with the exact error; Copy is wired.
    await fireEvent.click(screen.getByTestId("transcript-load-failed-details"));
    await tick();
    expect(screen.getByTestId("error-details-text")).toHaveTextContent(
      "journal read failed at /work/journal.jsonl",
    );
    await fireEvent.click(screen.getByTestId("error-details-copy"));
    expect(copyTextMock).toHaveBeenCalledWith("journal read failed at /work/journal.jsonl");
  });

  it("keeps the project-load Retry unavailable while any agent is replying", async () => {
    // It rereads every agent, and a reply still being written would show twice.
    const state = await loadState();
    const ws = await import("$lib/state/workspace.svelte");
    await state.registerAgent(CLAUDE_AGENT);
    ws.agentsByProject[PROJECT_ID] = [CLAUDE_AGENT];
    state.runtimes[CLAUDE_AGENT.id] = {
      ...state.runtimes[CLAUDE_AGENT.id]!,
      run_status: "processing",
    };
    const onRetryLoad = vi.fn();

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT],
        loadStatus: "failed",
        loadError: "journal read failed",
        onRetryLoad,
      },
    });
    const retry = screen.getByTestId("transcript-load-failed-retry");
    expect(retry).toHaveAttribute("aria-disabled", "true");
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await fireEvent.pointerEnter(retry);
      await vi.advanceTimersByTimeAsync(1100);
      expect(screen.getByTestId("tooltip-content")).toHaveTextContent(
        "Retry is available once every agent in this project has finished replying",
      );
    } finally {
      vi.useRealTimers();
    }
    await fireEvent.click(retry);
    expect(onRetryLoad).not.toHaveBeenCalled();

    state.runtimes[CLAUDE_AGENT.id] = { ...state.runtimes[CLAUDE_AGENT.id]!, run_status: "idle" };
    await waitFor(() =>
      expect(screen.getByTestId("transcript-load-failed-retry")).not.toHaveAttribute(
        "aria-disabled",
      ),
    );
    await fireEvent.click(screen.getByTestId("transcript-load-failed-retry"));
    expect(onRetryLoad).toHaveBeenCalledTimes(1);
  });

  it("suppresses the empty-state message when the project load failed", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT],
        loadStatus: "failed",
        loadError: "boom",
      },
    });

    expect(screen.getByTestId("transcript-load-failed")).toBeInTheDocument();
    // No contradictory "this project is empty" copy beneath the failure.
    expect(screen.queryByText(/no messages yet/i)).toBeNull();
  });

  it("suppresses the empty-state message when an agent's history failed", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const rt = state.runtimes[CLAUDE_AGENT.id];
    if (rt === undefined) throw new Error("runtime missing");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...rt,
      hydration_status: "failed",
      hydration_error: "boom",
    };

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("agent-hydration-failed")).toBeInTheDocument();
    expect(screen.queryByText(/no messages yet/i)).toBeNull();
  });

  it("renders a per-agent failure banner naming the agent, with Details showing the verbatim error", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const rt = state.runtimes[CLAUDE_AGENT.id];
    if (rt === undefined) throw new Error("runtime missing");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...rt,
      hydration_status: "failed",
      hydration_error: "I/O error reading session file /x.jsonl: permission denied",
    };

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const banner = screen.getByTestId("agent-hydration-failed");
    expect(banner).toHaveTextContent("Couldn't load alice's history");

    await fireEvent.click(screen.getByTestId("agent-hydration-failed-details"));
    await tick();
    expect(screen.getByTestId("error-details-text")).toHaveTextContent(
      "I/O error reading session file /x.jsonl: permission denied",
    );
  });

  /// A project whose history has loaded with `agent` in it, answering the
  /// project read an agent's Retry makes with `read`.
  async function loadedProjectWith(
    agent: AgentRecord,
    read: () => Promise<unknown>,
  ): Promise<void> {
    const ws = await import("$lib/state/workspace.svelte");
    ws.agentsByProject[PROJECT_ID] = [agent];
    ws.conversations[PROJECT_ID] = { items: [], status: "complete" };
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") return await read();
      return cmd === "project_session_fingerprints" ? [] : null;
    });
  }

  function loadedAgent(agent: AgentRecord): unknown {
    return { items: [], agents: [{ agent_id: agent.id, warnings: [], load_error: null }] };
  }

  it("Retry on a per-agent banner rereads through the project read and clears the banner on success", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const rt = state.runtimes[CLAUDE_AGENT.id];
    if (rt === undefined) throw new Error("runtime missing");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...rt,
      hydration_status: "failed",
      hydration_error: "permission denied",
    };
    await loadedProjectWith(CLAUDE_AGENT, async () => loadedAgent(CLAUDE_AGENT));

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    expect(screen.getByTestId("agent-hydration-failed")).toBeInTheDocument();

    await fireEvent.click(screen.getByTestId("agent-hydration-failed-retry"));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("load_project_conversation", {
        projectId: PROJECT_ID,
      }),
    );
    await waitFor(() => expect(screen.queryByTestId("agent-hydration-failed")).toBeNull());
    expect(state.runtimes[CLAUDE_AGENT.id]?.hydration_status).toBe("complete");
    expect(state.runtimes[CLAUDE_AGENT.id]?.hydration_error).toBeUndefined();
  });

  it("keeps the per-agent Retry unavailable until the project's history has loaded", async () => {
    // Retry rereads through the project read, which needs the project loaded;
    // until then the project's own load reads this agent too.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.runtimes[CLAUDE_AGENT.id] = {
      ...state.runtimes[CLAUDE_AGENT.id]!,
      hydration_status: "failed",
      hydration_error: "permission denied",
    };
    await loadedProjectWith(CLAUDE_AGENT, async () => loadedAgent(CLAUDE_AGENT));
    const ws = await import("$lib/state/workspace.svelte");
    ws.conversations[PROJECT_ID] = { items: [], status: "loading" };

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const retry = screen.getByTestId("agent-hydration-failed-retry");
    expect(retry).toHaveAttribute("aria-disabled", "true");
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await fireEvent.pointerEnter(retry);
      await vi.advanceTimersByTimeAsync(1100);
      expect(screen.getByTestId("tooltip-content")).toHaveTextContent(
        "Retry is available once the project's history has loaded.",
      );
    } finally {
      vi.useRealTimers();
    }
    await fireEvent.click(retry);
    expect(invokeMock).not.toHaveBeenCalledWith("load_project_conversation", expect.anything());

    ws.conversations[PROJECT_ID] = { items: [], status: "complete" };
    await waitFor(() =>
      expect(screen.getByTestId("agent-hydration-failed-retry")).not.toHaveAttribute(
        "aria-disabled",
      ),
    );
  });

  it("keeps the per-agent Retry unavailable while the agent is replying", async () => {
    // A reread while a reply is still being written finds a half-written copy
    // that can't be matched to the one on screen, so it would show twice.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.runtimes[CLAUDE_AGENT.id] = {
      ...state.runtimes[CLAUDE_AGENT.id]!,
      run_status: "processing",
      hydration_status: "failed",
      hydration_error: "permission denied",
    };

    await loadedProjectWith(CLAUDE_AGENT, async () => loadedAgent(CLAUDE_AGENT));

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const retry = screen.getByTestId("agent-hydration-failed-retry");
    expect(retry).toHaveAttribute("aria-disabled", "true");
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await fireEvent.pointerEnter(retry);
      await vi.advanceTimersByTimeAsync(1100);
      expect(screen.getByTestId("tooltip-content")).toHaveTextContent(
        `Retry is available once ${CLAUDE_AGENT.name} has finished replying`,
      );
    } finally {
      vi.useRealTimers();
    }
    await fireEvent.click(retry);
    expect(invokeMock).not.toHaveBeenCalledWith("load_project_conversation", expect.anything());

    state.runtimes[CLAUDE_AGENT.id] = { ...state.runtimes[CLAUDE_AGENT.id]!, run_status: "idle" };
    await waitFor(() =>
      expect(screen.getByTestId("agent-hydration-failed-retry")).not.toHaveAttribute(
        "aria-disabled",
      ),
    );
    await fireEvent.click(screen.getByTestId("agent-hydration-failed-retry"));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("load_project_conversation", {
        projectId: PROJECT_ID,
      }),
    );
  });

  it("keeps the per-agent banner when Retry fails again", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const rt = state.runtimes[CLAUDE_AGENT.id];
    if (rt === undefined) throw new Error("runtime missing");
    state.runtimes[CLAUDE_AGENT.id] = {
      ...rt,
      hydration_status: "failed",
      hydration_error: "first error",
    };

    await loadedProjectWith(CLAUDE_AGENT, async () => {
      throw new Error("still broken");
    });

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});
    await fireEvent.click(screen.getByTestId("agent-hydration-failed-retry"));

    await waitFor(() =>
      expect(state.runtimes[CLAUDE_AGENT.id]?.hydration_error).toBe("still broken"),
    );
    expect(screen.getByTestId("agent-hydration-failed")).toBeInTheDocument();
    warnSpy.mockRestore();
  });

  // --- Per-turn model/effort footer (history, independent of the sidebar) -----

  it("agent-turn footer renders the turn's model and effort", async () => {
    const state = await loadState();
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "hi" }],
        model: "gpt-5.5",
        effort: "high",
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    expect(screen.getByTestId("message-model")).toHaveTextContent("gpt-5.5 (high)");
  });

  it("agent-turn footer names an Antigravity model by its display name, and keeps other ids", async () => {
    const state = await loadState();
    const antigravity: AgentRecord = {
      ...CLAUDE_AGENT,
      id: "00000000-0000-7000-8000-000000000ccc",
      name: "carol",
      harness: "antigravity",
    };
    const turn = (agentId: string, turnId: string, model: string) => ({
      role: "agent" as const,
      turn_id: turnId,
      agent_id: agentId,
      started_at: "2026-05-16T00:00:01Z",
      status: "complete" as const,
      items: [{ item_kind: "text" as const, kind: "text" as const, text: "hi" }],
      model,
      effort: "high",
    });
    state.transcripts[antigravity.id] = [
      turn(antigravity.id, "agy-known", "gemini-4-neon"),
      {
        ...turn(antigravity.id, "agy-unknown", "gemini-5-preview"),
        started_at: "2026-05-16T00:00:02Z",
      },
    ];
    state.transcripts[CODEX_AGENT.id] = [
      { ...turn(CODEX_AGENT.id, "codex", "gpt-6.2-sol"), started_at: "2026-05-16T00:00:03Z" },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [antigravity, CODEX_AGENT] },
    });

    expect(screen.getAllByTestId("message-model").map((el) => el.textContent?.trim())).toEqual([
      "Gemini 4 Neon (high)",
      "gemini-5-preview (high)",
      "gpt-6.2-sol (high)",
    ]);
  });

  it("agent-turn footer shows a bare model when the turn carries no effort", async () => {
    const state = await loadState();
    // A Claude agent left on "Default": we pass no `--effort`, so nothing is
    // stamped live and the model renders unqualified.
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "hi" }],
        model: "claude-opus-4-8",
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("message-model")).toHaveTextContent("claude-opus-4-8");
    expect(screen.getByTestId("message-model")).not.toHaveTextContent("(");
  });

  it("agent-turn footer pairs a Claude turn's model and effort", async () => {
    const state = await loadState();
    // Claude carries per-turn effort since CLI 2.1.212 (stamped live from the
    // dispatched selection, read back from the session file on reopen), so it
    // renders the same paired shape Codex does.
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "hi" }],
        model: "claude-opus-5",
        effort: "high",
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("message-model")).toHaveTextContent("claude-opus-5 (high)");
  });

  it("agent-turn footer withholds model and effort on a failed turn", async () => {
    const state = await loadState();
    // A failed turn's reported execution config is unreliable, so neither axis
    // is shown. Effort needs its own gate: a failed turn often carries no model,
    // and an ungated effort would render a bare level with nothing to qualify.
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "failed",
        error: "boom",
        items: [],
        effort: "high",
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("message-model")).toBeNull();
  });

  it("agent-turn footer withholds a Codex turn's effort when the turn failed", async () => {
    const state = await loadState();
    // Codex stamps `turn_context.effort` on its terminal regardless of outcome,
    // so this path predates Claude carrying effort at all.
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "failed",
        error: "boom",
        items: [],
        model: "gpt-5.6-sol",
        effort: "high",
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    expect(screen.queryByTestId("message-model")).toBeNull();
  });

  it("agent-turn footer omits model/effort when the turn carries neither", async () => {
    const state = await loadState();
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "hi" }],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByTestId("turn")).toBeInTheDocument();
    expect(screen.queryByTestId("message-model")).toBeNull();
  });
});

describe("UnifiedTranscript — attachments", () => {
  it("renders an image thumbnail and a file chip under a user message, never a raw path", async () => {
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    const imgPath = "/proj/.switchboard/projects/p/attachments/uuid__diagram.png";
    const filePath = "/proj/.switchboard/projects/p/attachments/uuid__data.bin";
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-1",
        agent_id: CODEX_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        text: "compare these",
        attachments: [
          { label: "image-1", kind: "image", path: imgPath, original_name: "diagram.png" },
          { label: "file-1", kind: "file", path: filePath, original_name: "data.bin" },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });

    const thumb = (await screen.findByTestId("attachment-thumb-image-1")) as HTMLImageElement;
    // The thumbnail uses convertFileSrc (asset:// URL), not the raw filesystem path.
    expect(thumb.getAttribute("src")).toContain("asset://");
    expect(thumb.getAttribute("src")).not.toBe(imgPath);
    expect(screen.getByTestId("attachment-file-file-1")).toHaveTextContent("data.bin");

    // The user bubble shows the prose + display names, never the staged paths.
    const turn = screen.getByTestId("turn");
    expect(turn.textContent).not.toContain(imgPath);
    expect(turn.textContent).not.toContain(filePath);
  });
});

/// `count` plain exchanges (prompt + one-line answer, nothing to expand) for
/// `agent`, one per second from `fromSecond`. Compact-mode tests use them to push
/// the units under test out of the recent-sends range, which opens expanded.
function paddingSends(agent: AgentRecord, count: number, fromSecond: number): Turn[] {
  const turns: Turn[] = [];
  for (let i = 0; i < count; i += 1) {
    const id = `pad-${agent.name}-${fromSecond + i}`;
    const at = `2026-05-16T00:00:${String(fromSecond + i).padStart(2, "0")}Z`;
    turns.push(
      {
        role: "user",
        turn_id: `u-${id}`,
        agent_id: agent.id,
        send_id: `send-${id}`,
        started_at: at,
        text: "padding",
      },
      {
        role: "agent",
        turn_id: `a-${id}`,
        agent_id: agent.id,
        send_id: `send-${id}`,
        started_at: at,
        ended_at: at,
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: `padding ${id}` }],
      },
    );
  }
  return turns;
}

describe("UnifiedTranscript compact mode", () => {
  type AgentTurn = Extract<Turn, { role: "agent" }>;
  type Item = AgentTurn["items"][number];

  const ANSWER = (text: string): Item => ({ item_kind: "text", kind: "text", text });
  const THINK = (text: string): Item => ({ item_kind: "text", kind: "thinking", text });
  const TOOL = (id: string): Item => ({
    item_kind: "tool",
    facet: { facet_kind: "other" },
    tool_use_id: id,
    kind: "builtin",
    name: "bash",
    input: {},
    output: "ok",
    is_error: false,
    started_at: "2026-05-16T00:00:01Z",
    completed_at: "2026-05-16T00:00:02Z",
  });

  function user(
    agent: AgentRecord,
    sendId: string,
    turnId: string,
    at: string,
  ): Extract<Turn, { role: "user" }> {
    return {
      role: "user",
      turn_id: turnId,
      agent_id: agent.id,
      send_id: sendId,
      started_at: at,
      text: "prompt",
    };
  }
  function done(
    agent: AgentRecord,
    sendId: string,
    turnId: string,
    startedAt: string,
    endedAt: string,
    items: Item[],
  ): AgentTurn {
    return {
      role: "agent",
      turn_id: turnId,
      agent_id: agent.id,
      send_id: sendId,
      started_at: startedAt,
      ended_at: endedAt,
      status: "complete",
      items,
    };
  }

  /// aria-label of the preview toggle inside an element ("Expand" when the unit
  /// is compact, "Collapse" when expanded), or null when there is no toggle.
  function toggleLabel(el: HTMLElement): string | null {
    return (
      el.querySelector('[data-testid="turn-preview-toggle"]')?.getAttribute("aria-label") ?? null
    );
  }
  function agentTurns(): HTMLElement[] {
    return screen.getAllByTestId("turn").filter((el) => el.getAttribute("data-role") === "agent");
  }

  it("renders an agent's latest response as full answer prose and an older one clipped", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        ANSWER("old first"),
        TOOL("t1"),
        ANSWER("old last"),
      ]),
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS - 1, 3),
      user(CLAUDE_AGENT, "send-b", "u-b", "2026-05-16T00:00:10Z"),
      done(CLAUDE_AGENT, "send-b", "a-b", "2026-05-16T00:00:11Z", "2026-05-16T00:00:12Z", [
        ANSWER("new first"),
        TOOL("t2"),
        ANSWER("new last"),
      ]),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const older = agentTurns()[0];
    const newest = agentTurns().at(-1);
    // Latest → expanded by default, including all answer prose and tool widgets.
    expect(within(newest!).getByText("new first")).toBeInTheDocument();
    expect(within(newest!).getByText("new last")).toBeInTheDocument();
    expect(within(newest!).getByTestId("tool-done")).toBeInTheDocument();
    // Older → clipped preview: all answer text, tools hidden.
    expect(within(older!).getByText("old first")).toBeInTheDocument();
    expect(within(older!).getByText("old last")).toBeInTheDocument();
    expect(within(older!).queryByTestId("tool-done")).toBeNull();
    // Older is collapsed by default; latest is expanded and can be collapsed.
    expect(toggleLabel(older!)).toBe("Expand");
    expect(toggleLabel(newest!)).toBe("Collapse");
  });

  it("keeps the recent sends expanded and clips the send just before them", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const turns: Turn[] = [];
    for (let i = 0; i <= EXPANDED_RECENT_SENDS; i += 1) {
      const at = `2026-05-16T00:00:${String(i * 10).padStart(2, "0")}Z`;
      turns.push(
        { ...user(CLAUDE_AGENT, `send-${i}`, `u-${i}`, at), text: "long prompt\n".repeat(40) },
        done(CLAUDE_AGENT, `send-${i}`, `a-${i}`, at, at, [TOOL(`t-${i}`), ANSWER(`answer ${i}`)]),
      );
    }
    state.transcripts[CLAUDE_AGENT.id] = turns;
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const userTurns = screen
      .getAllByTestId("turn")
      .filter((el) => el.getAttribute("data-role") === "user");
    const [oldestUser, ...recentUsers] = userTurns;
    const [oldestResponse, ...recentResponses] = agentTurns();
    expect(recentUsers).toHaveLength(EXPANDED_RECENT_SENDS);
    expect(recentResponses).toHaveLength(EXPANDED_RECENT_SENDS);

    // The send just outside the range: prompt clipped, response a clipped preview.
    expect(within(oldestUser!).getByTestId("preview-clip")).toBeInTheDocument();
    expect(within(oldestResponse!).queryByTestId("tool-done")).toBeNull();
    expect(toggleLabel(oldestResponse!)).toBe("Expand");
    // Every send in the range: prompt unclipped, response fully expanded.
    for (const el of recentUsers) expect(within(el).queryByTestId("preview-clip")).toBeNull();
    for (const el of recentResponses) {
      expect(within(el).getByTestId("tool-done")).toBeInTheDocument();
      expect(toggleLabel(el)).toBe("Collapse");
    }
  });

  it("does not count a queued send toward the recent range", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const turns: Turn[] = [];
    for (let i = 0; i < EXPANDED_RECENT_SENDS; i += 1) {
      const at = `2026-05-16T00:00:${String(i * 10).padStart(2, "0")}Z`;
      turns.push(
        user(CLAUDE_AGENT, `send-${i}`, `u-${i}`, at),
        done(CLAUDE_AGENT, `send-${i}`, `a-${i}`, at, at, [TOOL(`t-${i}`), ANSWER(`answer ${i}`)]),
      );
    }
    // Queued behind the others: nothing has started, so it must not push the
    // oldest exchange out of the range the user is reading.
    turns.push({ ...user(CLAUDE_AGENT, "send-q", "u-q", "2026-05-16T00:00:50Z"), pending: true });
    state.transcripts[CLAUDE_AGENT.id] = turns;
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const oldest = agentTurns()[0]!;
    expect(within(oldest).getByTestId("tool-done")).toBeInTheDocument();
    expect(toggleLabel(oldest)).toBe("Collapse");
  });

  it("expands a fan-out in the recent range even when no column is its agent's latest", async () => {
    // A later fan-out needs two sends in range, so a smaller range can't hold both.
    expect(EXPANDED_RECENT_SENDS).toBeGreaterThanOrEqual(2);
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // Two fan-outs to both agents: each agent's latest response is in the later
    // one, so only the recent range can keep the earlier one open.
    const fanout = (agent: AgentRecord, sendId: string, second: number, text: string): Turn[] => {
      const at = `2026-05-16T00:00:${String(second).padStart(2, "0")}Z`;
      return [
        { ...user(agent, sendId, `u-${sendId}-${agent.name}`, at), text: "fan" },
        done(agent, sendId, `a-${sendId}-${agent.name}`, at, at, [
          TOOL(`t-${sendId}`),
          ANSWER(text),
        ]),
      ];
    };
    state.transcripts[CLAUDE_AGENT.id] = [
      ...fanout(CLAUDE_AGENT, "send-f", 0, "Alice"),
      ...fanout(CLAUDE_AGENT, "send-g", 10, "Alice later"),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      ...fanout(CODEX_AGENT, "send-f", 0, "Bob"),
      ...fanout(CODEX_AGENT, "send-g", 10, "Bob later"),
      ...paddingSends(CODEX_AGENT, EXPANDED_RECENT_SENDS - 2, 20),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const [alice, bob] = screen.getAllByTestId("fanout-column");
    expect(within(alice!).getByTestId("tool-done")).toBeInTheDocument();
    expect(within(bob!).getByTestId("tool-done")).toBeInTheDocument();
    expect(toggleLabel(alice!)).toBe("Collapse");
    expect(toggleLabel(bob!)).toBe("Collapse");
  });

  it("collapses the oldest recent exchange when a queued send starts at the bottom", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const turns: Turn[] = [];
    for (let i = 0; i < EXPANDED_RECENT_SENDS; i += 1) {
      const at = `2026-05-16T00:00:${String(i * 10).padStart(2, "0")}Z`;
      turns.push(
        user(CLAUDE_AGENT, `send-${i}`, `u-${i}`, at),
        done(CLAUDE_AGENT, `send-${i}`, `a-${i}`, at, at, [TOOL(`t-${i}`), ANSWER(`answer ${i}`)]),
      );
    }
    const queued = {
      ...user(CLAUDE_AGENT, "send-q", "u-q", "2026-05-16T00:00:50Z"),
      pending: true as const,
    };
    state.transcripts[CLAUDE_AGENT.id] = [...turns, queued];
    setProjectCompact(PROJECT_ID, true);

    // A fresh transcript follows the bottom — the pinned view, where the range
    // moves as soon as a send starts.
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const oldest = agentTurns()[0]!;
    expect(toggleLabel(oldest)).toBe("Collapse");

    // Through the store writer, as the app does: it bumps the transcript
    // revision, which runs the scroll pass that applies the owed collapse.
    const { pending: _started, ...started } = queued;
    state.setTranscript(CLAUDE_AGENT.id, [...turns, started]);
    await tick();

    expect(within(oldest).queryByTestId("tool-done")).toBeNull();
    expect(toggleLabel(oldest)).toBe("Expand");
  });

  it("holds an exchange expanded while scrolled up, collapsing it back at the bottom", async () => {
    const state = await loadState();
    const jump = await import("$lib/state/transcriptJump.svelte");
    await state.registerAgent(CLAUDE_AGENT);
    const turns: Turn[] = [];
    for (let i = 0; i < EXPANDED_RECENT_SENDS; i += 1) {
      const at = `2026-05-16T00:00:${String(i * 10).padStart(2, "0")}Z`;
      turns.push(
        user(CLAUDE_AGENT, `send-${i}`, `u-${i}`, at),
        done(CLAUDE_AGENT, `send-${i}`, `a-${i}`, at, at, [TOOL(`t-${i}`), ANSWER(`answer ${i}`)]),
      );
    }
    state.transcripts[CLAUDE_AGENT.id] = turns;
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], paneId: "pane-x" },
    });
    const oldest = agentTurns()[0]!;

    // Jumping to the oldest reply scrolls up to it — the reader leaves the bottom.
    jump.requestJump(PROJECT_ID, "pane-x", "a:a-0");
    await tick();
    await tick();
    expect(hasOverrides(PROJECT_ID)).toBe(false);

    // A new send starts elsewhere (not a local send, so the view stays put) and
    // replies: the rules now collapse the oldest exchange, but not under the reader.
    state.transcripts[CLAUDE_AGENT.id] = [...turns, ...paddingSends(CLAUDE_AGENT, 1, 40)];
    await tick();
    expect(within(oldest).getByTestId("tool-done")).toBeInTheDocument();
    const heldReply = agentTurns().at(-1)!;
    expect(toggleLabel(heldReply)).toBeNull(); // short, single block: nothing to collapse

    // A local send returns the view to the bottom; the owed collapse happens.
    state.noteLocalSend(PROJECT_ID, "send-local", [CLAUDE_AGENT.id]);
    await tick();
    expect(within(oldest).queryByTestId("tool-done")).toBeNull();
    expect(toggleLabel(oldest)).toBe("Expand");
  });

  it("keeps holding replies that arrive while scrolled up, until back at the bottom", async () => {
    const state = await loadState();
    const jump = await import("$lib/state/transcriptJump.svelte");
    await state.registerAgent(CLAUDE_AGENT);
    const turns: Turn[] = [];
    for (let i = 0; i < EXPANDED_RECENT_SENDS; i += 1) {
      const at = `2026-05-16T00:00:${String(i * 10).padStart(2, "0")}Z`;
      turns.push(
        user(CLAUDE_AGENT, `send-${i}`, `u-${i}`, at),
        done(CLAUDE_AGENT, `send-${i}`, `a-${i}`, at, at, [TOOL(`t-${i}`), ANSWER(`answer ${i}`)]),
      );
    }
    state.setTranscript(CLAUDE_AGENT.id, turns);
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], paneId: "pane-x" },
    });
    jump.requestJump(PROJECT_ID, "pane-x", "a:a-0");
    await tick();
    await tick();

    // A reply arrives while scrolled up, then later sends push it out of the
    // range — it was never expanded when the reader left the bottom, but it
    // is held all the same.
    const arriving: Turn[] = [
      user(CLAUDE_AGENT, "send-new", "u-new", "2026-05-16T00:00:40Z"),
      done(CLAUDE_AGENT, "send-new", "a-new", "2026-05-16T00:00:40Z", "2026-05-16T00:00:40Z", [
        TOOL("t-new"),
        ANSWER("arrived"),
      ]),
    ];
    state.setTranscript(CLAUDE_AGENT.id, [...turns, ...arriving]);
    await tick();
    state.setTranscript(CLAUDE_AGENT.id, [
      ...turns,
      ...arriving,
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS, 50),
    ]);
    await tick();

    const arrived = screen
      .getAllByTestId("turn")
      .find((el) => el.getAttribute("data-preview-key") === "agent:a-new")!;
    expect(within(arrived).getByTestId("tool-done")).toBeInTheDocument();

    state.noteLocalSend(PROJECT_ID, "send-local", [CLAUDE_AGENT.id]);
    await tick();
    expect(within(arrived).queryByTestId("tool-done")).toBeNull();
    expect(toggleLabel(arrived)).toBe("Expand");
  });

  it("keeps a tool call the user opened open when its reply ages out", async () => {
    // Compact off (the suite default): the reply stays expanded throughout, so
    // leaving the recent range must not rebuild it.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const reply: Turn[] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        TOOL("ta"),
        ANSWER("A"),
      ]),
    ];
    state.setTranscript(CLAUDE_AGENT.id, reply);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const target = agentTurns()[0]!;
    await fireEvent.click(within(target).getByTestId("tool-row"));
    expect(within(target).getByTestId("tool-body")).toBeInTheDocument();

    state.setTranscript(CLAUDE_AGENT.id, [
      ...reply,
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS, 10),
    ]);
    state.noteLocalSend(PROJECT_ID, "send-local", [CLAUDE_AGENT.id]);
    await tick();

    expect(within(target).getByTestId("tool-body")).toBeInTheDocument();
  });

  it("keeps a tool call the user opened open when its fan-out column ages out", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    const column = (agent: AgentRecord): Turn[] => [
      { ...user(agent, "send-f", `u-f-${agent.name}`, "2026-05-16T00:00:00Z"), text: "fan" },
      done(agent, "send-f", `a-f-${agent.name}`, "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        TOOL(`t-${agent.name}`),
        ANSWER(agent.name),
      ]),
    ];
    state.setTranscript(CODEX_AGENT.id, column(CODEX_AGENT));
    state.setTranscript(CLAUDE_AGENT.id, column(CLAUDE_AGENT));

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });
    const alice = screen.getAllByTestId("fanout-column")[0]!;
    await fireEvent.click(within(alice).getByTestId("tool-row"));
    expect(within(alice).getByTestId("tool-body")).toBeInTheDocument();

    // Later replies from both agents: the column is neither in range nor either
    // agent's latest.
    state.setTranscript(CODEX_AGENT.id, [
      ...column(CODEX_AGENT),
      ...paddingSends(CODEX_AGENT, 1, 5),
    ]);
    state.setTranscript(CLAUDE_AGENT.id, [
      ...column(CLAUDE_AGENT),
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS, 10),
    ]);
    state.noteLocalSend(PROJECT_ID, "send-local", [CLAUDE_AGENT.id]);
    await tick();

    expect(within(alice).getByTestId("tool-body")).toBeInTheDocument();
  });

  describe("pinned messages", () => {
    const HYDRATION = "hk-a";
    const PIN_KEY = `agent:hydration:${CLAUDE_AGENT.id}:${HYDRATION}`;

    function pinnedReplyTranscript(): Turn[] {
      return [
        user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
        {
          ...done(CLAUDE_AGENT, "send-a", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
            TOOL("ta"),
            ANSWER("pinned answer"),
          ]),
          hydration_key: HYDRATION,
        },
        ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS, 10),
      ];
    }

    function mockPins(initial: string[]): void {
      invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
        if (cmd === "list_message_pins") {
          return initial.map((key) => ({ key, pinned_at: "2026-05-16T00:01:00Z" }));
        }
        if (cmd === "set_message_pin") {
          return args?.pinned === true
            ? [{ key: args.key, pinned_at: "2026-05-16T00:01:00Z" }]
            : [];
        }
        return null;
      });
    }

    it("keeps a pinned reply expanded after it leaves the recent range", async () => {
      mockPins([PIN_KEY]);
      const state = await loadState();
      await state.registerAgent(CLAUDE_AGENT);
      state.setTranscript(CLAUDE_AGENT.id, pinnedReplyTranscript());
      setProjectCompact(PROJECT_ID, true);

      render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

      const pinned = agentTurns()[0]!;
      await waitFor(() => expect(within(pinned).getByTestId("tool-done")).toBeInTheDocument());
      expect(toggleLabel(pinned)).toBe("Collapse");
    });

    it("keeps a manual collapse on a pinned reply", async () => {
      mockPins([PIN_KEY]);
      const state = await loadState();
      await state.registerAgent(CLAUDE_AGENT);
      state.setTranscript(CLAUDE_AGENT.id, pinnedReplyTranscript());
      setProjectCompact(PROJECT_ID, true);

      render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
      const pinned = agentTurns()[0]!;
      await waitFor(() => expect(toggleLabel(pinned)).toBe("Collapse"));
      await fireEvent.click(pinned.querySelector('[data-testid="turn-preview-toggle"]')!);
      expect(within(pinned).queryByTestId("tool-done")).toBeNull();

      state.setTranscript(CLAUDE_AGENT.id, [
        ...pinnedReplyTranscript(),
        ...paddingSends(CLAUDE_AGENT, 1, 30),
      ]);
      await tick();
      expect(within(pinned).queryByTestId("tool-done")).toBeNull();
      expect(toggleLabel(pinned)).toBe("Expand");
    });

    it("returns an unpinned reply to the normal rules", async () => {
      mockPins([PIN_KEY]);
      const state = await loadState();
      await state.registerAgent(CLAUDE_AGENT);
      state.setTranscript(CLAUDE_AGENT.id, pinnedReplyTranscript());
      setProjectCompact(PROJECT_ID, true);

      render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
      const pinned = agentTurns()[0]!;
      // Queried fresh: the pin control re-renders once pins load.
      const pinButton = (): Element => pinned.querySelector('[data-testid="message-pin"]')!;
      await waitFor(() => expect(pinButton()).toHaveAttribute("aria-pressed", "true"));
      expect(within(pinned).getByTestId("tool-done")).toBeInTheDocument();

      await fireEvent.click(pinButton());
      await waitFor(() => expect(pinButton()).toHaveAttribute("aria-pressed", "false"));
      await tick();
      expect(within(pinned).getByTestId("tool-done")).toBeInTheDocument();
      // Nothing collapses under the unpin click itself; the next update at the
      // bottom applies the rules, which no longer hold it open.
      state.setTranscript(CLAUDE_AGENT.id, [
        ...pinnedReplyTranscript(),
        ...paddingSends(CLAUDE_AGENT, 1, 30),
      ]);
      await tick();
      expect(within(pinned).queryByTestId("tool-done")).toBeNull();
      expect(toggleLabel(pinned)).toBe("Expand");
    });

    it("keeps a pinned prompt unclipped after it leaves the recent range", async () => {
      mockPins(["user:send:send-a"]);
      const state = await loadState();
      await state.registerAgent(CLAUDE_AGENT);
      state.setTranscript(CLAUDE_AGENT.id, [
        { ...user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"), text: "pinned prompt" },
        ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS, 10),
      ]);
      setProjectCompact(PROJECT_ID, true);

      render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

      const prompt = screen.getAllByTestId("turn")[0]!;
      await waitFor(() => expect(within(prompt).queryByTestId("preview-clip")).toBeNull());
    });
  });

  it("collapses a recent, non-latest reply to its final answer block", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        ANSWER("first block"),
        TOOL("ta"),
        ANSWER("final block"),
      ]),
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS - 1, 3),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const recent = agentTurns()[0]!;
    expect(toggleLabel(recent)).toBe("Collapse");
    await fireEvent.click(recent.querySelector('[data-testid="turn-preview-toggle"]')!);

    expect(within(recent).queryByText("first block")).toBeNull();
    expect(within(recent).getByText("final block")).toBeInTheDocument();
    expect(within(recent).queryByTestId("tool-done")).toBeNull();
  });

  it("shows a manually collapsed reply as the standard older preview once it ages out", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const reply: Turn[] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        ANSWER("first block"),
        TOOL("ta"),
        ANSWER("final block"),
      ]),
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS - 1, 3),
    ];
    state.transcripts[CLAUDE_AGENT.id] = reply;
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const target = agentTurns()[0]!;
    await fireEvent.click(target.querySelector('[data-testid="turn-preview-toggle"]')!);
    expect(within(target).queryByText("first block")).toBeNull();

    // One more send (at the bottom) moves it out of the recent range: it keeps
    // the user's collapse, now in the older preview that shows all answer prose.
    state.transcripts[CLAUDE_AGENT.id] = [...reply, ...paddingSends(CLAUDE_AGENT, 1, 20)];
    await tick();

    expect(toggleLabel(target)).toBe("Expand");
    expect(within(target).getByText("first block")).toBeInTheDocument();
    expect(within(target).getByText("final block")).toBeInTheDocument();
    expect(within(target).queryByTestId("tool-done")).toBeNull();
  });

  it("keeps each agent's most-recent response full even when another agent replied later", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // CLAUDE's only response is globally older than CODEX's, but it is still
    // CLAUDE's latest → it gets the latest-response treatment, not a clipped preview.
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-1", "u-1", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-1", "a-1", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        ANSWER("claude first"),
        ANSWER("claude last"),
      ]),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      user(CODEX_AGENT, "send-2", "u-2", "2026-05-16T00:00:09Z"),
      done(CODEX_AGENT, "send-2", "a-2", "2026-05-16T00:00:10Z", "2026-05-16T00:00:11Z", [
        ANSWER("codex first"),
        ANSWER("codex last"),
      ]),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const [claudeTurn, codexTurn] = agentTurns();
    expect(within(claudeTurn!).getByText("claude first")).toBeInTheDocument();
    expect(within(claudeTurn!).getByText("claude last")).toBeInTheDocument();
    expect(within(codexTurn!).getByText("codex first")).toBeInTheDocument();
    expect(within(codexTurn!).getByText("codex last")).toBeInTheDocument();
  });

  it("picks each agent's latest response by completion recency, not rendered order", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // send-a is anchored earlier (renders first) but finishes last within the
    // same second, using a different fractional precision than send-b.
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:05.500Z", [
        ANSWER("a first"),
        ANSWER("a last"),
      ]),
      user(CLAUDE_AGENT, "send-b", "u-b", "2026-05-16T00:00:02Z"),
      done(CLAUDE_AGENT, "send-b", "a-b", "2026-05-16T00:00:03Z", "2026-05-16T00:00:05Z", [
        ANSWER("b first"),
        TOOL("t-b"),
        ANSWER("b last"),
      ]),
      user(CLAUDE_AGENT, "send-c", "u-c", "2026-05-16T00:00:06Z"),
      done(CLAUDE_AGENT, "send-c", "a-c", "2026-05-16T00:00:07Z", "invalid", [
        ANSWER("invalid first"),
        TOOL("t-invalid"),
        ANSWER("invalid last"),
      ]),
    ];
    // Later sends to another agent take the recent range, so only the
    // latest-response rule can keep one of CLAUDE's responses expanded.
    state.transcripts[CODEX_AGENT.id] = paddingSends(CODEX_AGENT, EXPANDED_RECENT_SENDS, 8);
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const [first, second, invalid] = agentTurns();
    // send-a is the latest by recency → full answer prose.
    expect(within(first!).getByText("a first")).toBeInTheDocument();
    expect(within(first!).getByText("a last")).toBeInTheDocument();
    // send-b is older → clipped preview (all its answer text).
    expect(within(second!).getByText("b first")).toBeInTheDocument();
    expect(within(second!).getByText("b last")).toBeInTheDocument();
    expect(toggleLabel(first!)).toBe("Collapse");
    expect(toggleLabel(second!)).toBe("Expand");
    expect(toggleLabel(invalid!)).toBe("Expand");
  });

  it("renders each latest fan-out column as full answer prose", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // Earlier standalone send, then a later fan-out (each agent's latest).
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        ANSWER("solo first"),
        ANSWER("solo last"),
      ]),
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS - 1, 3),
      user(CLAUDE_AGENT, "send-b", "u-bc", "2026-05-16T00:00:10Z"),
      done(CLAUDE_AGENT, "send-b", "a-bc", "2026-05-16T00:00:11Z", "2026-05-16T00:00:13Z", [
        ANSWER("alice first"),
        ANSWER("alice last"),
      ]),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      user(CODEX_AGENT, "send-b", "u-bx", "2026-05-16T00:00:10Z"),
      done(CODEX_AGENT, "send-b", "a-bx", "2026-05-16T00:00:11Z", "2026-05-16T00:00:12Z", [
        ANSWER("bob first"),
        ANSWER("bob last"),
      ]),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const [aliceCol, bobCol] = screen.getAllByTestId("fanout-column");
    expect(within(aliceCol!).getByText("alice first")).toBeInTheDocument();
    expect(within(aliceCol!).getByText("alice last")).toBeInTheDocument();
    expect(within(bobCol!).getByText("bob first")).toBeInTheDocument();
    expect(within(bobCol!).getByText("bob last")).toBeInTheDocument();
    // Older standalone → clipped preview (all answer text).
    const solo = agentTurns()[0];
    expect(within(solo!).getByText("solo first")).toBeInTheDocument();
    expect(within(solo!).getByText("solo last")).toBeInTheDocument();
  });

  it("lets a manual toggle expand only that unit", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    // Each response has a tool call, so each has something to expand.
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        TOOL("ta"),
        ANSWER("A"),
      ]),
      user(CLAUDE_AGENT, "send-b", "u-b", "2026-05-16T00:00:10Z"),
      done(CLAUDE_AGENT, "send-b", "a-b", "2026-05-16T00:00:11Z", "2026-05-16T00:00:12Z", [
        TOOL("tb"),
        ANSWER("B"),
      ]),
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS - 1, 13),
      user(CLAUDE_AGENT, "send-c", "u-c", "2026-05-16T00:00:20Z"),
      done(CLAUDE_AGENT, "send-c", "a-c", "2026-05-16T00:00:21Z", "2026-05-16T00:00:22Z", [
        TOOL("tc"),
        ANSWER("C"),
      ]),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const [a, b] = agentTurns();
    const c = agentTurns().at(-1);
    // Older responses are collapsed by default; the latest response is expanded.
    expect(toggleLabel(a!)).toBe("Expand");
    expect(toggleLabel(b!)).toBe("Expand");
    expect(toggleLabel(c!)).toBe("Collapse");
    await fireEvent.click(a!.querySelector('[data-testid="turn-preview-toggle"]')!);
    expect(toggleLabel(a!)).toBe("Collapse"); // now expanded
    expect(toggleLabel(b!)).toBe("Expand"); // unchanged
    expect(toggleLabel(c!)).toBe("Collapse"); // unchanged
  });

  it("expands only the standalone response selected by a navigator jump", async () => {
    const state = await loadState();
    const jump = await import("$lib/state/transcriptJump.svelte");
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        TOOL("ta"),
        ANSWER("A"),
      ]),
      user(CLAUDE_AGENT, "send-b", "u-b", "2026-05-16T00:00:10Z"),
      done(CLAUDE_AGENT, "send-b", "a-b", "2026-05-16T00:00:11Z", "2026-05-16T00:00:12Z", [
        TOOL("tb"),
        ANSWER("B"),
      ]),
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS - 1, 13),
      user(CLAUDE_AGENT, "send-c", "u-c", "2026-05-16T00:00:20Z"),
      done(CLAUDE_AGENT, "send-c", "a-c", "2026-05-16T00:00:21Z", "2026-05-16T00:00:22Z", [
        TOOL("tc"),
        ANSWER("C"),
      ]),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], paneId: "pane-x" },
    });

    const [a, b] = agentTurns();
    expect(within(a!).queryByTestId("tool-row")).toBeNull();
    expect(within(b!).queryByTestId("tool-row")).toBeNull();

    jump.requestJump(PROJECT_ID, "pane-x", "a:a-a");
    await tick();
    await tick();

    expect(within(a!).getByTestId("tool-row")).toBeInTheDocument();
    expect(within(b!).queryByTestId("tool-row")).toBeNull();
  });

  it("expands a user message selected by a navigator jump", async () => {
    const state = await loadState();
    const jump = await import("$lib/state/transcriptJump.svelte");
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-a",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-a",
        started_at: "2026-05-16T00:00:00Z",
        text: "long prompt\n".repeat(40),
      },
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS, 1),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], paneId: "pane-x" },
    });

    const userTurn = screen.getAllByTestId("turn")[0]!;
    const clip = within(userTurn).getByTestId("preview-clip");
    Object.defineProperties(clip, {
      scrollHeight: { configurable: true, value: 400 },
      clientHeight: { configurable: true, value: 100 },
    });

    jump.requestJump(PROJECT_ID, "pane-x", "u:send-a");
    await tick();
    await tick();

    expect(within(userTurn).queryByTestId("preview-clip")).toBeNull();
  });

  it("expands only the selected agent column in a fan-out", async () => {
    const state = await loadState();
    const jump = await import("$lib/state/transcriptJump.svelte");
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-f", "u-fa", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-f", "a-fa", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        TOOL("ta"),
        ANSWER("Alice"),
      ]),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      user(CODEX_AGENT, "send-f", "u-fb", "2026-05-16T00:00:00Z"),
      done(CODEX_AGENT, "send-f", "a-fb", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        TOOL("tb"),
        ANSWER("Bob"),
      ]),
    ];
    setProjectCompact(PROJECT_ID, true);
    toggleKey(PROJECT_ID, `fanout:send-f:${CLAUDE_AGENT.id}`, false);
    toggleKey(PROJECT_ID, `fanout:send-f:${CODEX_AGENT.id}`, false);

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT, CODEX_AGENT],
        paneId: "pane-x",
      },
    });

    const [alice, bob] = screen.getAllByTestId("fanout-column");
    expect(within(alice!).queryByTestId("tool-row")).toBeNull();
    expect(within(bob!).queryByTestId("tool-row")).toBeNull();

    jump.requestJump(PROJECT_ID, "pane-x", "a:a-fb");
    await tick();
    await tick();

    expect(within(alice!).queryByTestId("tool-row")).toBeNull();
    expect(within(bob!).getByTestId("tool-row")).toBeInTheDocument();
  });

  it("does not pin an expanded-by-default latest response open after a jump", async () => {
    const state = await loadState();
    const jump = await import("$lib/state/transcriptJump.svelte");
    await state.registerAgent(CLAUDE_AGENT);
    const latest = done(
      CLAUDE_AGENT,
      "send-a",
      "a-a",
      "2026-05-16T00:00:01Z",
      "2026-05-16T00:00:02Z",
      [TOOL("ta"), ANSWER("A")],
    );
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      latest,
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], paneId: "pane-x" },
    });

    const response = agentTurns()[0]!;
    expect(within(response).getByTestId("tool-row")).toBeInTheDocument();
    expect(hasOverrides(PROJECT_ID)).toBe(false);

    jump.requestJump(PROJECT_ID, "pane-x", "a:a-a");
    await tick();
    await tick();
    expect(hasOverrides(PROJECT_ID)).toBe(false);

    // Later sends age it out. The jump left the view scrolled up, where nothing
    // collapses; a local send returns it to the bottom, where it must — no
    // override from the jump holds it open.
    state.transcripts[CLAUDE_AGENT.id] = [
      ...state.transcripts[CLAUDE_AGENT.id]!,
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS, 11),
    ];
    state.noteLocalSend(PROJECT_ID, "send-local", [CLAUDE_AGENT.id]);
    await tick();

    expect(within(response).queryByTestId("tool-row")).toBeNull();
  });

  it("renders no compact toggle on a queued row", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.dispatchUserTurn(CLAUDE_AGENT.id, "u-q", "later", [], "send-q", "2026-05-16T00:00:00Z");
    state.recordSendAccepted(CLAUDE_AGENT.id, "u-q", "msg-q");
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const queuedRow = agentTurns().find((el) => el.querySelector('[data-testid="turn-queued"]'));
    expect(queuedRow).toBeDefined();
    expect(toggleLabel(queuedRow!)).toBeNull();
  });

  it("renders no compact toggle on an outcome-only row", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    setProjectCompact(PROJECT_ID, true);

    const overlay: ConversationItem[] = [
      {
        kind: "outcome",
        turn_id: "o-1",
        send_id: "send-a",
        agent_id: CLAUDE_AGENT.id,
        status: "failed",
        reason: "boom",
        at: "2026-05-16T00:00:05Z",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], overlay },
    });

    const outcome = screen.getByTestId("turn-outcome");
    expect(toggleLabel(outcome)).toBeNull();
  });

  it("renders a compaction marker attributed to its own agent, not project-wide", async () => {
    // Multi-agent project: a compaction marker for one agent must render in that
    // agent's lane (carrying its agent id + name), not as a project-wide divider
    // that would misread as "the whole project compacted".
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);

    const overlay: ConversationItem[] = [
      {
        kind: "system_marker",
        id: "marker-1",
        agent_id: CLAUDE_AGENT.id,
        marker: { marker_kind: "compaction", summary: "the recap text", context_after: null },
        at: "2026-05-16T00:00:05Z",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT], overlay },
    });

    const markers = screen.getAllByTestId("system-marker");
    expect(markers).toHaveLength(1);
    expect(markers[0]).toHaveAttribute("data-agent-id", CLAUDE_AGENT.id);
    expect(markers[0]!.querySelector('[data-testid="turn-agent-name"]')).not.toBeNull();
    // The recap sits behind the label, COLLAPSED by default — a regression
    // that mounts it open would flood long transcripts with full recaps. The
    // body renders only while open, so its absence is the collapsed proof.
    const marker = screen.getByTestId("compaction-marker");
    expect(marker).toHaveTextContent("Context compacted");
    expect(screen.queryByTestId("compaction-body")).toBeNull();

    await fireEvent.click(within(marker).getByTestId("compaction-row"));
    expect(screen.getByTestId("compaction-body")).toHaveTextContent("the recap text");
  });

  it("renders a compaction marker with no summary as its label alone", async () => {
    // Codex encrypts its summary, so its marker carries none: no glimpse, no
    // expand control, and no "Copy summary" that would copy nothing. A blank
    // summary is treated the same way.
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);

    for (const summary of [null, "  \n"]) {
      const overlay: ConversationItem[] = [
        {
          kind: "system_marker",
          id: "marker-1",
          agent_id: CODEX_AGENT.id,
          marker: { marker_kind: "compaction", summary, context_after: null },
          at: "2026-05-16T00:00:05Z",
        },
      ];

      const { unmount } = render(UnifiedTranscript, {
        props: { projectId: PROJECT_ID, agents: [CODEX_AGENT], overlay },
      });

      const marker = screen.getByTestId("compaction-marker");
      expect(marker).toHaveTextContent("Context compacted");
      expect(within(marker).getByTestId("compaction-row").tagName).not.toBe("BUTTON");
      expect(within(marker).queryByRole("button")).toBeNull();
      expect(screen.queryByTestId("compaction-preview")).toBeNull();
      expect(
        screen.getByTestId("system-marker").querySelector('[data-testid="message-copy"]'),
      ).toBeNull();
      unmount();
    }
  });

  it("offers a compaction marker's summary for copying", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const overlay: ConversationItem[] = [
      {
        kind: "system_marker",
        id: "marker-1",
        agent_id: CLAUDE_AGENT.id,
        marker: { marker_kind: "compaction", summary: "the recap text", context_after: null },
        at: "2026-05-16T00:00:05Z",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], overlay },
    });

    expect(
      screen.getByTestId("system-marker").querySelector('[data-testid="message-copy"]'),
    ).not.toBeNull();
  });

  it("renders a slash-command marker with the command text", async () => {
    // A bare `/compact` (and future `/clear`, `/model`) surfaces as a
    // non-correlating SlashCommand marker — shown so the user sees it ran, but it
    // never grouped a send. It renders in its agent's lane, carrying the command.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    const overlay: ConversationItem[] = [
      {
        kind: "system_marker",
        id: "marker-1",
        agent_id: CLAUDE_AGENT.id,
        marker: { marker_kind: "slash_command", command: "/compact" },
        at: "2026-05-16T00:00:05Z",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], overlay },
    });

    const marker = screen.getByTestId("slash-command-marker");
    expect(marker).toHaveTextContent("/compact");
    expect(marker.closest('[data-testid="system-marker"]')).toHaveAttribute(
      "data-agent-id",
      CLAUDE_AGENT.id,
    );
  });

  it("explains a Codex fork's missing earlier conversation above the fork's own turns", async () => {
    // The loader couldn't follow the fork's pointer into its parent's session
    // file, so it sent the fork's own turns plus this marker, stamped at the
    // fork's creation. Both must render: the turns are real, and the marker
    // says why nothing comes before them.
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [
      user(CODEX_AGENT, "send-a", "u-a", "2026-05-16T00:00:10Z"),
      done(CODEX_AGENT, "send-a", "a-1", "2026-05-16T00:00:11Z", "2026-05-16T00:00:12Z", [
        ANSWER("the fork's own answer"),
      ]),
    ];
    const overlay: ConversationItem[] = [
      {
        kind: "system_marker",
        id: "marker-1",
        agent_id: CODEX_AGENT.id,
        marker: {
          marker_kind: "inherited_history_unavailable",
          reason: "not_found",
          rollout_id: "01a12c22-a3f8-71e2-b51e-ca72562cfabb",
        },
        at: "2026-05-16T00:00:05Z",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CODEX_AGENT], overlay },
    });

    const marker = screen.getByTestId("inherited-history-marker");
    expect(marker).toHaveTextContent("Earlier conversation unavailable");
    expect(marker).toHaveTextContent("can't continue this agent until that file is restored");
    expect(marker).toHaveTextContent("01a12c22-a3f8-71e2-b51e-ca72562cfabb");
    expect(marker.closest('[data-testid="system-marker"]')).toHaveAttribute(
      "data-agent-id",
      CODEX_AGENT.id,
    );
    expect(screen.getByText("the fork's own answer")).toBeInTheDocument();
    // Above the fork's own turns, not after them.
    const answer = screen.getByText("the fork's own answer");
    expect(marker.compareDocumentPosition(answer) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("leaves out the session line when the marker names no session", async () => {
    // A fork whose pointer named no session still explains the gap, without a
    // dangling "Codex session" label.
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    const overlay: ConversationItem[] = [
      {
        kind: "system_marker",
        id: "marker-1",
        agent_id: CODEX_AGENT.id,
        marker: { marker_kind: "inherited_history_unavailable", reason: "changed", rollout_id: "" },
        at: "2026-05-16T00:00:05Z",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CODEX_AGENT], overlay },
    });

    expect(screen.getByTestId("inherited-history-marker")).toHaveTextContent(
      "Earlier conversation unavailable",
    );
    expect(screen.queryByTestId("inherited-history-session")).toBeNull();
  });

  it("hides tool calls and thinking widgets in a compact completed response", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-1", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        THINK("private reasoning"),
        TOOL("t1"),
        ANSWER("the answer"),
      ]),
    ];
    // Force this single (latest) turn compact via an explicit override.
    toggleKey(PROJECT_ID, "agent:a-1", false);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("turn-thinking")).toBeNull();
    expect(screen.queryByTestId("tool-done")).toBeNull();
    expect(screen.getByText("the answer")).toBeInTheDocument();
    // Copy is unaffected by the compact preview.
    expect(agentTurns()[0]!.querySelector('[data-testid="message-copy"]')).not.toBeNull();
  });

  it("shows a hidden-items indicator with the tool-call count on a compact response", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-1", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        TOOL("t1"),
        TOOL("t2"),
        ANSWER("done"),
      ]),
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS - 1, 3),
      user(CLAUDE_AGENT, "send-b", "u-b", "2026-05-16T00:00:10Z"),
      done(CLAUDE_AGENT, "send-b", "a-2", "2026-05-16T00:00:11Z", "2026-05-16T00:00:12Z", [
        ANSWER("newest"),
      ]),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const indicator = screen.getByTestId("hidden-items-indicator");
    expect(indicator).toHaveTextContent("2 tool calls");
    // Clicking it expands the response, revealing the tools.
    expect(screen.queryByTestId("tool-done")).toBeNull();
    await fireEvent.click(indicator);
    expect(screen.getAllByTestId("tool-done").length).toBe(2);
    expect(screen.queryByTestId("hidden-items-indicator")).toBeNull();
  });

  it("shows the hidden-items indicator on an older clipped response too", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-old", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        TOOL("t1"),
        ANSWER("older answer"),
      ]),
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS - 1, 3),
      user(CLAUDE_AGENT, "send-b", "u-b", "2026-05-16T00:00:10Z"),
      done(CLAUDE_AGENT, "send-b", "a-new", "2026-05-16T00:00:11Z", "2026-05-16T00:00:12Z", [
        ANSWER("newest"),
      ]),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    // The older (clipped) response hid a tool → indicator present with the count.
    const older = agentTurns()[0]!;
    expect(within(older).getByTestId("hidden-items-indicator")).toHaveTextContent("1 tool call");
    // The newest (latest-response view, no tools) hides nothing non-text → no indicator.
    expect(within(agentTurns().at(-1)!).queryByTestId("hidden-items-indicator")).toBeNull();
  });

  it("shows no toggle when collapsing would hide nothing (short, no tools)", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    // A short user prompt and a single-block agent answer with no tools: the
    // collapsed and expanded views are identical, so neither shows a toggle.
    // (A long message that overflows the clip gets one via DOM measurement,
    // which jsdom can't exercise — verified in the real app.)
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-1", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        ANSWER("hi"),
      ]),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const userRow = screen
      .getAllByTestId("turn")
      .find((el) => el.getAttribute("data-role") === "user");
    expect(toggleLabel(userRow!)).toBeNull();
    expect(toggleLabel(agentTurns()[0]!)).toBeNull();
    // The content still renders (just without a redundant toggle).
    expect(within(userRow!).getByText("prompt")).toBeInTheDocument();
    expect(screen.getByText("hi")).toBeInTheDocument();
  });

  it("does not give a streaming response a compact preview", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      {
        role: "agent",
        turn_id: "a-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-a",
        started_at: "2026-05-16T00:00:01Z",
        status: "streaming",
        items: [ANSWER("streaming…")],
      },
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const [streaming] = agentTurns();
    expect(toggleLabel(streaming!)).toBeNull(); // no compact toggle while streaming
    expect(screen.getByTestId("turn-working")).toBeInTheDocument(); // live footer stays
  });

  it("offers a per-message toggle even with compact mode off, compacting only that unit", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    setProjectCompact(PROJECT_ID, false);
    state.transcripts[CLAUDE_AGENT.id] = [
      user(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      done(CLAUDE_AGENT, "send-a", "a-1", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z", [
        TOOL("t1"),
        ANSWER("the answer"),
      ]),
    ];
    // Compact mode is OFF (default).
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const [turn] = agentTurns();
    expect(toggleLabel(turn!)).toBe("Collapse"); // expanded, but a toggle is offered
    expect(screen.getByTestId("tool-done")).toBeInTheDocument();

    await fireEvent.click(turn!.querySelector('[data-testid="turn-preview-toggle"]')!);
    expect(toggleLabel(turn!)).toBe("Expand"); // now compact
    expect(screen.queryByTestId("tool-done")).toBeNull(); // tool suppressed
  });
});

describe("UnifiedTranscript live streaming layout", () => {
  // jsdom has no layout, so the bottom-pin scroll math can't be exercised here
  // (covered by browser tests). These cover the DOM contract: standalone
  // responses use the outer transcript scroll, concurrent fan-out columns cap
  // independently, and the live footer stays outside the content wrapper.
  const text = (t: string) => ({ item_kind: "text" as const, kind: "text" as const, text: t });
  function streaming(agent: AgentRecord, sendId: string, turnId: string, body: string): Turn {
    return {
      role: "agent",
      turn_id: turnId,
      agent_id: agent.id,
      send_id: sendId,
      started_at: "2026-05-16T00:00:01Z",
      status: "streaming",
      items: [text(body)],
    };
  }
  function complete(agent: AgentRecord, sendId: string, turnId: string, body: string): Turn {
    return {
      role: "agent",
      turn_id: turnId,
      agent_id: agent.id,
      send_id: sendId,
      started_at: "2026-05-16T00:00:01Z",
      ended_at: "2026-05-16T00:00:02Z",
      status: "complete",
      items: [text(body)],
    };
  }

  it("leaves a streaming standalone response uncapped and keeps the footer outside", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-1",
        started_at: "2026-05-16T00:00:00Z",
        text: "go",
      },
      streaming(CLAUDE_AGENT, "send-1", "a-1", "streaming output"),
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const scroll = screen.getByTestId("turn-live-scroll");
    expect(scroll).toHaveTextContent("streaming output");
    expect(scroll).toHaveClass("overflow-visible");
    expect(scroll).not.toHaveClass("max-h-[75cqh]", "overflow-y-auto");
    // The working/cancel footer is rendered as a sibling, never inside the
    // streaming content wrapper.
    expect(scroll.querySelector('[data-testid="turn-working"]')).toBeNull();
    expect(screen.getByTestId("turn-working")).toBeInTheDocument();
  });

  it("caps each streaming fan-out column independently", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-a",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-f",
        started_at: "2026-05-16T00:00:00Z",
        text: "fan",
      },
      streaming(CLAUDE_AGENT, "send-f", "a-a", "alice streaming"),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-b",
        agent_id: CODEX_AGENT.id,
        send_id: "send-f",
        started_at: "2026-05-16T00:00:00Z",
        text: "fan",
      },
      streaming(CODEX_AGENT, "send-f", "a-b", "bob streaming"),
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    expect(screen.getAllByTestId("turn-live-scroll")).toHaveLength(2);
    // Each column's footer stays outside its own cap.
    for (const scroll of screen.getAllByTestId("turn-live-scroll")) {
      expect(scroll).toHaveClass("max-h-[75cqh]", "overflow-y-auto");
      expect(scroll.querySelector('[data-testid="turn-working"]')).toBeNull();
    }
    expect(screen.getAllByTestId("turn-working")).toHaveLength(2);
  });

  it("drops streaming fan-out caps once any sibling column finishes", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-a",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-f",
        started_at: "2026-05-16T00:00:00Z",
        text: "fan",
      },
      complete(CLAUDE_AGENT, "send-f", "a-a", "alice final answer"),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-b",
        agent_id: CODEX_AGENT.id,
        send_id: "send-f",
        started_at: "2026-05-16T00:00:00Z",
        text: "fan",
      },
      streaming(CODEX_AGENT, "send-f", "a-b", "bob still streaming"),
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    expect(screen.getByText("alice final answer")).toBeInTheDocument();
    const scroll = screen.getByTestId("turn-live-scroll");
    expect(scroll).toHaveTextContent("bob still streaming");
    expect(scroll).toHaveClass("overflow-visible");
    expect(scroll).not.toHaveClass("max-h-[75cqh]", "overflow-y-auto");
  });

  it("keeps streaming fan-out caps while a sibling column is queued", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-a",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-f",
        started_at: "2026-05-16T00:00:00Z",
        text: "fan",
      },
      streaming(CLAUDE_AGENT, "send-f", "a-a", "alice streaming"),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-b",
        agent_id: CODEX_AGENT.id,
        send_id: "send-f",
        started_at: "2026-05-16T00:00:00Z",
        text: "fan",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    expect(screen.getByTestId("fanout-queued")).toHaveTextContent("Queued");
    const scroll = screen.getByTestId("turn-live-scroll");
    expect(scroll).toHaveTextContent("alice streaming");
    expect(scroll).toHaveClass("max-h-[75cqh]", "overflow-y-auto");
  });

  it("removes the cap once the turn completes, leaving the latest response expanded", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-1",
        started_at: "2026-05-16T00:00:00Z",
        text: "go",
      },
      {
        role: "agent",
        turn_id: "a-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-1",
        started_at: "2026-05-16T00:00:01Z",
        ended_at: "2026-05-16T00:00:02Z",
        status: "complete",
        items: [text("final answer")],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.queryByTestId("turn-live-scroll")).toBeNull(); // cap gone
    expect(screen.getByText("final answer")).toBeInTheDocument(); // latest, expanded
    expect(screen.queryByTestId("turn-working")).toBeNull();
  });
});

describe("UnifiedTranscript fan-out group control", () => {
  // These cases lean on compact-on defaults (older groups collapsed, latest set
  // expanded), which is the app default; opt back in after the suite-wide off.
  beforeEach(() => {
    setProjectCompact(PROJECT_ID, true);
  });

  const text = (t: string) => ({ item_kind: "text" as const, kind: "text" as const, text: t });
  const tool = (id: string) => ({
    item_kind: "tool" as const,
    facet: { facet_kind: "other" as const } as const,
    tool_use_id: id,
    kind: "builtin" as const,
    name: "bash",
    input: {},
    output: "ok",
    is_error: false,
    started_at: "2026-05-16T00:00:01Z",
    completed_at: "2026-05-16T00:00:02Z",
  });
  function u(agent: AgentRecord, sendId: string, turnId: string, at: string): Turn {
    return {
      role: "user",
      turn_id: turnId,
      agent_id: agent.id,
      send_id: sendId,
      started_at: at,
      text: "fan",
    };
  }
  // A response with a tool call so it has something to expand → a real toggle.
  function a(
    agent: AgentRecord,
    sendId: string,
    turnId: string,
    started: string,
    ended: string,
  ): Turn {
    return {
      role: "agent",
      turn_id: turnId,
      agent_id: agent.id,
      send_id: sendId,
      started_at: started,
      ended_at: ended,
      status: "complete",
      items: [tool(`${turnId}-t`), text(`${agent.name} reply`)],
    };
  }
  function columnLabels(group: HTMLElement): (string | null)[] {
    return [...group.querySelectorAll('[data-testid="fanout-column"]')].map(
      (col) =>
        col.querySelector('[data-testid="turn-preview-toggle"]')?.getAttribute("aria-label") ??
        null,
    );
  }
  function groupToggle(group: HTMLElement): HTMLElement {
    return group.querySelector('[data-testid="fanout-preview-toggle-all"]')!;
  }

  it("renders the group control with the responses, not inside the user message", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      u(CLAUDE_AGENT, "send-f", "u-a", "2026-05-16T00:00:00Z"),
      a(CLAUDE_AGENT, "send-f", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:03Z"),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      u(CODEX_AGENT, "send-f", "u-b", "2026-05-16T00:00:00Z"),
      a(CODEX_AGENT, "send-f", "a-b", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z"),
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const group = screen.getByTestId("fanout-group");
    const userTurn = within(group)
      .getAllByTestId("turn")
      .find((el) => el.getAttribute("data-role") === "user")!;
    // The toggle-all must not live inside the user message's hover scope (that
    // was leaking the user prompt's meta onto response hover).
    expect(userTurn.querySelector('[data-testid="fanout-preview-toggle-all"]')).toBeNull();
    const footer = within(group).getByTestId("fanout-actions-footer");
    expect(footer).toContainElement(groupToggle(group));
  });

  it("shows a per-column hidden-items indicator and expands the column on click", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // `a()` includes a tool call, so each collapsed column hides a tool → indicator.
    state.transcripts[CLAUDE_AGENT.id] = [
      u(CLAUDE_AGENT, "send-f", "u-a", "2026-05-16T00:00:00Z"),
      a(CLAUDE_AGENT, "send-f", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:03Z"),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      u(CODEX_AGENT, "send-f", "u-b", "2026-05-16T00:00:00Z"),
      a(CODEX_AGENT, "send-f", "a-b", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z"),
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const [aliceCol] = screen.getAllByTestId("fanout-column");
    await fireEvent.click(within(aliceCol!).getByTestId("turn-preview-toggle"));
    const indicator = within(aliceCol!).getByTestId("hidden-items-indicator");
    expect(indicator).toHaveTextContent("1 tool call");
    expect(within(aliceCol!).queryByTestId("tool-done")).toBeNull(); // tool hidden while collapsed
    await fireEvent.click(indicator);
    expect(within(aliceCol!).getByTestId("tool-done")).toBeInTheDocument(); // expanded
  });

  it("expands all columns when none is, and collapses all when any is", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // A single fan-out → both columns start expanded (each agent's latest response).
    state.transcripts[CLAUDE_AGENT.id] = [
      u(CLAUDE_AGENT, "send-f", "u-a", "2026-05-16T00:00:00Z"),
      a(CLAUDE_AGENT, "send-f", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:03Z"),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      u(CODEX_AGENT, "send-f", "u-b", "2026-05-16T00:00:00Z"),
      a(CODEX_AGENT, "send-f", "a-b", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z"),
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const group = screen.getByTestId("fanout-group");
    expect(columnLabels(group)).toEqual(["Collapse", "Collapse"]); // both expanded
    expect(groupToggle(group)).toHaveAttribute("aria-label", "Collapse all responses above");

    await fireEvent.click(groupToggle(group));
    expect(columnLabels(group)).toEqual(["Expand", "Expand"]); // all collapsed
    expect(groupToggle(group)).toHaveAttribute("aria-label", "Expand all responses above");

    await fireEvent.click(groupToggle(group));
    expect(columnLabels(group)).toEqual(["Collapse", "Collapse"]); // all expanded again
  });

  it("affects only its own fan-out group", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // Two fan-outs, plus later standalone sends so neither fan-out is the
    // latest set or in the recent-sends range → both groups' columns start
    // compact by default.
    state.transcripts[CLAUDE_AGENT.id] = [
      u(CLAUDE_AGENT, "send-a", "u-a", "2026-05-16T00:00:00Z"),
      a(CLAUDE_AGENT, "send-a", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z"),
      u(CLAUDE_AGENT, "send-b", "u-b", "2026-05-16T00:00:10Z"),
      a(CLAUDE_AGENT, "send-b", "a-b", "2026-05-16T00:00:11Z", "2026-05-16T00:00:12Z"),
      {
        role: "user",
        turn_id: "u-z",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-z",
        started_at: "2026-05-16T00:00:20Z",
        text: "solo",
      },
      {
        role: "agent",
        turn_id: "a-z",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-z",
        started_at: "2026-05-16T00:00:21Z",
        ended_at: "2026-05-16T00:00:22Z",
        status: "complete",
        items: [text("latest solo")],
      },
    ];
    state.transcripts[CODEX_AGENT.id] = [
      u(CODEX_AGENT, "send-a", "uc-a", "2026-05-16T00:00:00Z"),
      a(CODEX_AGENT, "send-a", "ac-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z"),
      u(CODEX_AGENT, "send-b", "uc-b", "2026-05-16T00:00:10Z"),
      a(CODEX_AGENT, "send-b", "ac-b", "2026-05-16T00:00:11Z", "2026-05-16T00:00:12Z"),
      {
        role: "user",
        turn_id: "uc-z",
        agent_id: CODEX_AGENT.id,
        send_id: "send-z-codex",
        started_at: "2026-05-16T00:00:20Z",
        text: "solo",
      },
      {
        role: "agent",
        turn_id: "ac-z",
        agent_id: CODEX_AGENT.id,
        send_id: "send-z-codex",
        started_at: "2026-05-16T00:00:21Z",
        ended_at: "2026-05-16T00:00:22Z",
        status: "complete",
        items: [text("latest solo codex")],
      },
      ...paddingSends(CODEX_AGENT, EXPANDED_RECENT_SENDS, 23),
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const [groupA, groupB] = screen.getAllByTestId("fanout-group");
    expect(columnLabels(groupA!)).toEqual(["Expand", "Expand"]); // both compact
    expect(columnLabels(groupB!)).toEqual(["Expand", "Expand"]);

    await fireEvent.click(groupToggle(groupA!));
    expect(columnLabels(groupA!)).toEqual(["Collapse", "Collapse"]); // group A expanded
    expect(columnLabels(groupB!)).toEqual(["Expand", "Expand"]); // group B untouched
  });

  it("leaves columns individually toggleable after a group toggle", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      u(CLAUDE_AGENT, "send-f", "u-a", "2026-05-16T00:00:00Z"),
      a(CLAUDE_AGENT, "send-f", "a-a", "2026-05-16T00:00:01Z", "2026-05-16T00:00:03Z"),
    ];
    state.transcripts[CODEX_AGENT.id] = [
      u(CODEX_AGENT, "send-f", "u-b", "2026-05-16T00:00:00Z"),
      a(CODEX_AGENT, "send-f", "a-b", "2026-05-16T00:00:01Z", "2026-05-16T00:00:02Z"),
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const group = screen.getByTestId("fanout-group");
    expect(columnLabels(group)).toEqual(["Collapse", "Collapse"]); // both expanded by default
    await fireEvent.click(groupToggle(group)); // collapse both
    expect(columnLabels(group)).toEqual(["Expand", "Expand"]);

    // Expand just the first column individually — the group toggle wrote
    // per-column overrides, so each column is still independently controllable.
    const firstColToggle = group
      .querySelectorAll('[data-testid="fanout-column"]')[0]!
      .querySelector('[data-testid="turn-preview-toggle"]')!;
    await fireEvent.click(firstColToggle);
    expect(columnLabels(group)).toEqual(["Collapse", "Expand"]);
  });
});

describe("UnifiedTranscript terminal-response collapse", () => {
  beforeEach(() => {
    setProjectCompact(PROJECT_ID, true);
  });

  function agentTurnEl(): HTMLElement {
    return screen.getAllByTestId("turn").find((el) => el.getAttribute("data-role") === "agent")!;
  }

  it("gives a cancelled response a compact toggle (it is terminal, with content)", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: "s-1",
        started_at: "2026-05-16T00:00:00Z",
        text: "go",
      },
      {
        role: "agent",
        turn_id: "a-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: "s-1",
        started_at: "2026-05-16T00:00:01Z",
        ended_at: "2026-05-16T00:00:02Z",
        status: "cancelled",
        items: [
          { item_kind: "text", kind: "text", text: "partial work before cancel" },
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "ct",
            kind: "builtin",
            name: "bash",
            input: {},
            output: "ok",
            is_error: false,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
        ],
      },
    ];

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    // Previously a cancelled response had no toggle and never collapsed; now it
    // collapses and (having a hidden tool call) offers a toggle.
    const toggle = agentTurnEl().querySelector('[data-testid="turn-preview-toggle"]');
    expect(toggle).not.toBeNull();
    expect(toggle).toHaveAttribute("aria-label", "Collapse"); // expanded by default (latest response)
    await fireEvent.click(toggle!);
    expect(agentTurnEl().querySelector('[data-testid="turn-preview-toggle"]')).toHaveAttribute(
      "aria-label",
      "Expand",
    ); // now collapsed
  });

  it("collapses a dangling streaming-on-disk turn closed by an outcome marker", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    // The exact dangling case: parser left status `streaming` (model owed a
    // continuation), but an outcome marker closed it → it is terminal, not live.
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: "s-1",
        started_at: "2026-05-16T00:00:00Z",
        text: "go",
      },
      {
        role: "agent",
        turn_id: "a-1",
        agent_id: CLAUDE_AGENT.id,
        send_id: "s-1",
        started_at: "2026-05-16T00:00:01Z",
        status: "streaming",
        items: [
          { item_kind: "text", kind: "text", text: "dangling text" },
          {
            item_kind: "tool",
            facet: { facet_kind: "other" },
            tool_use_id: "dt",
            kind: "builtin",
            name: "bash",
            input: {},
            output: "ok",
            is_error: false,
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
        ],
      },
    ];
    const overlay: ConversationItem[] = [
      {
        kind: "outcome",
        turn_id: "a-1",
        send_id: "s-1",
        agent_id: CLAUDE_AGENT.id,
        status: "cancelled",
        reason: null,
        at: "2026-05-16T00:00:05Z",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], overlay },
    });

    // It must not be treated as live (no working footer / live cap) but must be
    // collapsible (has a toggle) — the bug was neither toggle nor collapse.
    expect(screen.queryByTestId("turn-working")).toBeNull();
    expect(screen.queryByTestId("turn-live-scroll")).toBeNull();
    expect(agentTurnEl().querySelector('[data-testid="turn-preview-toggle"]')).not.toBeNull();
  });

  it("marks a content-less edit as unavailable on an outcome-closed streaming turn", async () => {
    // The Codex edit placeholder must not promise "diff will appear when the
    // turn completes" on a turn that will never complete: status is
    // `streaming` on disk (killed mid-flight), but the outcome marker closed
    // it, so the tool row must treat it as settled.
    const state = await loadState();
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-1",
        agent_id: CODEX_AGENT.id,
        send_id: "s-1",
        started_at: "2026-05-16T00:00:00Z",
        text: "edit it",
      },
      {
        role: "agent",
        turn_id: "a-1",
        agent_id: CODEX_AGENT.id,
        send_id: "s-1",
        started_at: "2026-05-16T00:00:01Z",
        status: "streaming",
        items: [
          {
            item_kind: "tool",
            facet: {
              facet_kind: "edit",
              files: [{ path: "/repo/a.ts", change: "modified", edits: [], truncated: false }],
            },
            tool_use_id: "edit-1",
            kind: "builtin",
            name: "file_change",
            input: {},
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
        ],
      },
    ];
    const overlay: ConversationItem[] = [
      {
        kind: "outcome",
        turn_id: "a-1",
        send_id: "s-1",
        agent_id: CODEX_AGENT.id,
        status: "cancelled",
        reason: null,
        at: "2026-05-16T00:00:05Z",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CODEX_AGENT], overlay },
    });

    expect(screen.getByTestId("tool-edit-pending")).toHaveTextContent(
      "Diff content unavailable for this edit.",
    );
  });

  it("marks a content-less edit as unavailable in an outcome-closed fan-out column", async () => {
    // Same contract through the fan-out rendering path: the closed column
    // passes live=false into the shared turn body, so the placeholder must
    // read settled there too.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-a",
        agent_id: CLAUDE_AGENT.id,
        send_id: "s-fan",
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "a-a",
        agent_id: CLAUDE_AGENT.id,
        send_id: "s-fan",
        started_at: "2026-05-16T00:00:01Z",
        status: "streaming",
        items: [
          {
            item_kind: "tool",
            facet: {
              facet_kind: "edit",
              files: [{ path: "/repo/a.ts", change: "modified", edits: [], truncated: false }],
            },
            tool_use_id: "edit-fan",
            kind: "builtin",
            name: "file_change",
            input: {},
            started_at: "2026-05-16T00:00:01Z",
            completed_at: "2026-05-16T00:00:02Z",
          },
        ],
      },
    ];
    state.transcripts[CODEX_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-b",
        agent_id: CODEX_AGENT.id,
        send_id: "s-fan",
        started_at: "2026-05-16T00:00:00Z",
        text: "fan out",
      },
      {
        role: "agent",
        turn_id: "a-b",
        agent_id: CODEX_AGENT.id,
        send_id: "s-fan",
        started_at: "2026-05-16T00:00:02Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "bob reply" }],
      },
    ];
    const overlay: ConversationItem[] = [
      {
        kind: "outcome",
        turn_id: "o-a",
        send_id: "s-fan",
        agent_id: CLAUDE_AGENT.id,
        status: "cancelled",
        reason: null,
        at: "2026-05-16T00:00:05Z",
      },
    ];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT], overlay },
    });

    const column = screen.getAllByTestId("fanout-column")[0]!;
    expect(within(column).getByTestId("tool-edit-pending")).toHaveTextContent(
      "Diff content unavailable for this edit.",
    );
  });
});

describe("UnifiedTranscript loading state", () => {
  it("centers a large spinner with the title while loading with no rows yet", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "loading" },
    });

    const loading = screen.getByTestId("transcript-loading");
    expect(loading).toHaveTextContent("Loading history…");
    // The same centered spinner+title look as the project-loading EmptyState.
    expect(loading.querySelector(".animate-spin")).not.toBeNull();
    expect(loading).toHaveClass("items-center", "justify-center");
  });

  it("keeps the small inline note when rows are already on screen", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "user-1",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:00Z",
        text: "hi",
      },
    ];

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "loading" },
    });

    // Visible content must not be covered by a centered takeover.
    const loading = screen.getByTestId("transcript-loading");
    expect(loading.querySelector(".animate-spin")).toBeNull();
    expect(screen.getByText("hi")).toBeInTheDocument();
  });
});

describe("model footer visibility", () => {
  it("shows the model only on completed turns, never on failed/cancelled ones", async () => {
    // Harnesses stamp placeholder models on terminal-failure events (Claude
    // records the literal "<synthetic>") — a non-complete turn's model is a
    // leaked sentinel, not information.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "agent",
        turn_id: "agent-ok",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:01Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "done" }],
        model: "claude-fable-5",
      },
      {
        role: "agent",
        turn_id: "agent-bad",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T00:00:02Z",
        status: "failed",
        items: [{ item_kind: "text", kind: "text", text: "partial" }],
        error: "boom",
        model: "<synthetic>",
      },
    ];

    const UnifiedTranscript = (await import("./UnifiedTranscript.svelte")).default;
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const models = screen.getAllByTestId("message-model").map((el) => el.textContent);
    expect(models).toContain("claude-fable-5");
    expect(models.join(" ")).not.toContain("synthetic");
  });
});

describe("UnifiedTranscript — cross-agent forward", () => {
  async function loadHeld() {
    return await import("$lib/state/heldForwards.svelte");
  }

  afterEach(async () => {
    (await loadHeld())._testing.reset();
  });

  it("renders a held forward as a 'waiting for…' row, cancellable via cancel_forward", async () => {
    const state = await loadState();
    const held = await loadHeld();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    held.addHeldForward(PROJECT_ID, {
      forwardId: "fwd-1",
      sendId: "s-1",
      body: "please aggregate",
      sources: [{ id: CODEX_AGENT.id, name: "bob" }],
      recipients: [CLAUDE_AGENT.id],
    });

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const heldEl = await screen.findByTestId("held-forward");
    // Distinct copy from a busy recipient's "Queued…", and the body is verbatim.
    expect(heldEl).toHaveTextContent("waiting for bob");
    expect(heldEl).toHaveTextContent("please aggregate");
    expect(screen.queryByTestId("turn-queued")).toBeNull();

    await fireEvent.click(screen.getByTestId("held-forward-cancel"));
    expect(invokeMock).toHaveBeenCalledWith(
      "cancel_forward",
      expect.objectContaining({ forwardId: "fwd-1" }),
    );
    // Cancelling a held forward does NOT cancel the source agents' turns.
    expect(invokeMock.mock.calls.some(([c]) => c === "cancel_turn" || c === "cancel_send")).toBe(
      false,
    );
  });

  it("shows the prompt name on a held prompt forward, whose body is always empty", async () => {
    const state = await loadState();
    const held = await loadHeld();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    held.addHeldForward(PROJECT_ID, {
      forwardId: "fwd-1",
      sendId: "s-1",
      body: "",
      sources: [{ id: CODEX_AGENT.id, name: "bob" }],
      recipients: [CLAUDE_AGENT.id],
      promptName: "Summarize thread",
    });

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    const heldEl = await screen.findByTestId("held-forward");
    expect(heldEl).toHaveTextContent("Summarize thread");
    expect(heldEl).toHaveTextContent("waiting for bob");
  });

  it("clears the held-forward indicator when the forward resolves (removed from store)", async () => {
    const state = await loadState();
    const held = await loadHeld();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    held.addHeldForward(PROJECT_ID, {
      forwardId: "fwd-1",
      sendId: "s-1",
      body: "please aggregate",
      sources: [{ id: CODEX_AGENT.id, name: "bob" }],
      recipients: [CLAUDE_AGENT.id],
    });

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT] },
    });

    expect(await screen.findByTestId("held-forward")).toBeInTheDocument();

    // Simulate `forward_message` resolving: the compose-bar closure removes the
    // held entry. The indicator must disappear.
    held.removeHeldForward(PROJECT_ID, "fwd-1");
    await tick();
    await waitFor(() => {
      expect(screen.queryByTestId("held-forward")).toBeNull();
    });
  });

  it("shows a held forward only in the pane(s) that contain its recipient", async () => {
    // Each pane renders its own UnifiedTranscript scoped to its agents. A held
    // forward must show in the recipient's pane only — not leak into a pane that
    // doesn't contain the recipient (where the name would also resolve "unknown").
    const state = await loadState();
    const held = await loadHeld();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    held.addHeldForward(PROJECT_ID, {
      forwardId: "fwd-1",
      sendId: "s-1",
      body: "aggregate",
      sources: [{ id: CODEX_AGENT.id, name: "bob" }],
      recipients: [CLAUDE_AGENT.id],
    });

    // This pane holds only the *source* (codex), not the recipient (claude).
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });
    expect(screen.queryByTestId("held-forward")).toBeNull();
  });

  it("names only the sources in the held row — the recipient is implicit in its own pane", async () => {
    // The row renders in the recipient's pane under the forwarded body, so
    // naming the recipient was redundant (and once caused a cross-pane
    // "Forward to unknown" bug — structurally impossible now that recipient
    // names left the row entirely).
    const state = await loadState();
    const held = await loadHeld();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    held.addHeldForward(PROJECT_ID, {
      forwardId: "fwd-1",
      sendId: "s-1",
      body: "x",
      sources: [{ id: CODEX_AGENT.id, name: "bob" }],
      recipients: [CLAUDE_AGENT.id, CODEX_AGENT.id],
    });

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const heldEl = await screen.findByTestId("held-forward");
    expect(heldEl).toHaveTextContent("waiting for bob");
    expect(heldEl).not.toHaveTextContent("alice");
    expect(heldEl).not.toHaveTextContent("unknown");
  });

  it("renders a forward verbatim, marked via its body sentinel", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    // A forward dispatches as a normal send; the marker is derived from the
    // body's sentinel (durable across reload), not a live store. There is no
    // partial-empty caption: a source with no forwardable text blocks the
    // send at the backend, so a dispatched forward is always complete.
    const body = "=== START forwarded from bob ===\nthe review\n=== END forwarded from bob ===";
    state.dispatchUserTurn(CLAUDE_AGENT.id, "u-1", body, [], "s-2", "2026-05-16T00:00:00Z");

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const turn = await waitFor(() => {
      const userTurn = screen
        .getAllByTestId("turn")
        .find((t) => t.getAttribute("data-role") === "user");
      if (!userTurn) throw new Error("no user turn yet");
      return userTurn;
    });
    // Verbatim: the sentinel text is present, unchanged; marked as a forward.
    expect(turn).toHaveTextContent("START forwarded from bob");
    expect(turn).toHaveAttribute("data-forwarded", "true");
    expect(screen.queryByTestId("forward-caption")).toBeNull();
  });

  it("bands only the forwarded blocks, leaving the user's typed text plain", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const body =
      "Please aggregate these:\n\n=== START forwarded from bob ===\nthe review\n=== END forwarded from bob ===";
    state.dispatchUserTurn(CLAUDE_AGENT.id, "u-1", body, [], "s-2", "2026-05-16T00:00:00Z");

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const block = await screen.findByTestId("quoted-block");
    // The band wraps the forwarded block (sentinel + content) verbatim…
    expect(block).toHaveTextContent("START forwarded from bob");
    expect(block).toHaveTextContent("the review");
    // …but NOT the user's own typed text (which renders plain, outside the band).
    expect(block).not.toHaveTextContent("Please aggregate these");
  });

  it("does not band a block whose START and END agents don't pair", async () => {
    // Defensive: the canonical backend shape always pairs START X / END X. Stray
    // or pasted sentinel-looking text with mismatched agents must not mis-band —
    // it falls through to plain rendering (no quoted-block).
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const body = "=== START forwarded from alice ===\nx\n=== END forwarded from bob ===";
    state.dispatchUserTurn(CLAUDE_AGENT.id, "u-1", body, [], "s-1", "2026-05-16T00:00:00Z");

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await waitFor(() => expect(screen.getAllByTestId("turn").length).toBeGreaterThan(0));
    expect(screen.queryByTestId("quoted-block")).toBeNull();
  });

  it("bands a workflow aggregation (`response from`) block without marking it a manual forward", async () => {
    // `aggregated_responses(...)` emits `=== START response from <agent> ===`
    // blocks — a different sentinel than a manual forward's `forwarded from`. The
    // band is purely presentational and must cover this shape too; but the turn is
    // NOT a manual forward, so `data-forwarded` stays false (no caption).
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const body =
      "Here's feedback from several reviewers:\n\n=== START response from rev-1 ===\nLGTM\n=== END response from rev-1 ===";
    state.dispatchUserTurn(CLAUDE_AGENT.id, "u-1", body, [], "s-9", "2026-05-16T00:00:00Z");

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const block = await screen.findByTestId("quoted-block");
    // The aggregation block is banded verbatim (sentinel + content)…
    expect(block).toHaveTextContent("START response from rev-1");
    expect(block).toHaveTextContent("LGTM");
    // …the user's own lead-in text stays plain, outside the band…
    expect(block).not.toHaveTextContent("Here's feedback from several reviewers");
    // …and the turn is not marked a manual forward.
    const turn = screen.getAllByTestId("turn").find((t) => t.getAttribute("data-role") === "user")!;
    expect(turn).toHaveAttribute("data-forwarded", "false");
  });

  it("bands multiple adjacent `response from` blocks separately (the real fan-in shape)", async () => {
    // `aggregated_responses(reviewers)` joins one block per reviewer; the band must
    // split them, not merge two reviews into one block.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const body =
      "=== START response from rev-1 ===\nfirst\n=== END response from rev-1 ===\n\n=== START response from rev-2 ===\nsecond\n=== END response from rev-2 ===";
    state.dispatchUserTurn(CLAUDE_AGENT.id, "u-1", body, [], "s-10", "2026-05-16T00:00:00Z");

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await waitFor(() => expect(screen.getAllByTestId("turn").length).toBeGreaterThan(0));
    const blocks = screen.getAllByTestId("quoted-block");
    expect(blocks).toHaveLength(2);
    expect(blocks[0]).toHaveTextContent("START response from rev-1");
    expect(blocks[0]).toHaveTextContent("first");
    expect(blocks[1]).toHaveTextContent("START response from rev-2");
    expect(blocks[1]).toHaveTextContent("second");
  });

  it("does not band a block whose START and END keywords don't pair", async () => {
    // The keyword backreference (`\2`) requires START/END to share the keyword, so a
    // `forwarded` START can't close on a `response` END — it falls through plain.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const body = "=== START forwarded from alice ===\nx\n=== END response from alice ===";
    state.dispatchUserTurn(CLAUDE_AGENT.id, "u-1", body, [], "s-11", "2026-05-16T00:00:00Z");

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await waitFor(() => expect(screen.getAllByTestId("turn").length).toBeGreaterThan(0));
    expect(screen.queryByTestId("quoted-block")).toBeNull();
  });

  it("does not mark an ordinary (non-forward) user message", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.dispatchUserTurn(CLAUDE_AGENT.id, "u-1", "just a normal message", [], "s-3");

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const turn = await waitFor(() => {
      const userTurn = screen
        .getAllByTestId("turn")
        .find((t) => t.getAttribute("data-role") === "user");
      if (!userTurn) throw new Error("no user turn yet");
      return userTurn;
    });
    expect(turn).toHaveAttribute("data-forwarded", "false");
    expect(screen.queryByTestId("forward-caption")).toBeNull();
  });
});

describe("UnifiedTranscript render windowing", () => {
  // Sourced from the same module the component uses, so a tuning change there
  // flows here automatically — seed sizes and expectations below are expressed
  // relative to these.
  const WINDOW = INITIAL_WINDOW;
  const BATCH = REVEAL_BATCH;
  // Comfortably more blocks than the window, so the tail is bounded with history
  // above it.
  const OVER = WINDOW * 3;

  // One standalone agent turn renders as one render block (no fan-out), so a
  // block count maps directly to a turn count. `hour` orders distinct groups on
  // the global timeline (the merge sorts by `started_at`); turn ids embed it so
  // groups never collide.
  function agentTurns(agent: AgentRecord, n: number, hour = 0): Turn[] {
    const hh = String(hour).padStart(2, "0");
    const turns: Turn[] = [];
    for (let k = 0; k < n; k++) {
      const mm = String(Math.floor(k / 60)).padStart(2, "0");
      const ss = String(k % 60).padStart(2, "0");
      turns.push({
        role: "agent",
        turn_id: `aturn-${agent.id}-${hour}-${k}`,
        agent_id: agent.id,
        started_at: `2026-05-16T${hh}:${mm}:${ss}Z`,
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: `msg ${hour}-${k}` }],
      });
    }
    return turns;
  }

  function blockCount(): number {
    return screen.queryAllByTestId("transcript-block").length;
  }

  // The headline guard: the component mounts before history loads, so the window
  // must seed when content *settles* (loadStatus → complete), not at mount. A
  // naive "seed at mount from blocks.length" passes a pre-seeded test but renders
  // everything here.
  it("windows to the tail once content settles (mount-loading → complete)", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    const view = render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "loading" },
    });
    await tick();
    expect(blockCount()).toBe(0);

    // Mirrors hydrateProject: turns land and status flips to complete together.
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, OVER);
    await view.rerender({ projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "complete" });
    await tick();

    expect(blockCount()).toBe(WINDOW);
    expect(screen.queryByText(`msg 0-${OVER - 1}`)).not.toBeNull(); // newest mounted
    expect(screen.queryByText("msg 0-0")).toBeNull(); // oldest windowed out
  });

  // Load-start resets the journal overlay but not the per-agent transcripts
  // store, so a re-open can show stale content while loadStatus is back to
  // loading. The window must stay bounded even in that transitional frame
  // (never mount the full stale transcript), yet must not LOCK to that stale
  // snapshot — the authoritative seed lands on complete.
  it("bounds the window while loading on stale content, then reseeds on complete", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, OVER);
    const view = render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "loading" },
    });
    await tick();

    // Bounded already, mid-load — the full stale transcript never mounts.
    expect(blockCount()).toBe(WINDOW);

    await view.rerender({ projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "complete" });
    await tick();

    expect(blockCount()).toBe(WINDOW);
    expect(screen.queryByText(`msg 0-${OVER - 1}`)).not.toBeNull();
  });

  it("renders a short transcript in full (no window edge)", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, 10);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "complete" },
    });
    await tick();

    expect(blockCount()).toBe(10);
    expect(screen.queryByText("msg 0-0")).not.toBeNull();
    expect(screen.queryByText("msg 0-9")).not.toBeNull();
    // Nothing windowed off the top → no upward-reveal sentinel.
    expect(screen.queryByTestId("reveal-sentinel")).toBeNull();
  });

  // A new turn appends at the end. The cursor must not advance (advancing would
  // unmount the oldest visible block, re-parsing markdown and disturbing scroll);
  // the window grows by one at the bottom.
  it("holds the cursor on live append", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, OVER);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "complete" },
    });
    await tick();
    expect(blockCount()).toBe(WINDOW);

    state.transcripts[CLAUDE_AGENT.id] = [
      ...agentTurns(CLAUDE_AGENT, OVER),
      {
        role: "agent",
        turn_id: "aturn-new",
        agent_id: CLAUDE_AGENT.id,
        started_at: "2026-05-16T01:00:00Z",
        status: "complete",
        items: [{ item_kind: "text", kind: "text", text: "fresh reply" }],
      },
    ];
    await tick();

    expect(blockCount()).toBe(WINDOW + 1);
    expect(screen.queryByText("fresh reply")).not.toBeNull(); // appended, mounted
    // The prior window edge (first visible block) is still mounted.
    expect(screen.queryByText(`msg 0-${OVER - WINDOW}`)).not.toBeNull();
  });

  // A failed-then-retried agent: blocks is empty at the first `complete`, so a
  // project-identity-only guard would seed at 0 and then render everything when
  // the retry lands. Reseeding on an oldest-block change keeps it bounded.
  it("reseeds when a late hydration fills history at the front", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "complete" },
    });
    await tick();
    expect(blockCount()).toBe(0);

    // Retry lands the full history after the initial (empty) completion.
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, OVER);
    await tick();

    expect(blockCount()).toBe(WINDOW);
    expect(screen.queryByText(`msg 0-${OVER - 1}`)).not.toBeNull();
    expect(screen.queryByText("msg 0-0")).toBeNull();
  });

  it("reseeds to the new tail on project-identity change", async () => {
    const state = await loadState();
    const PROJECT_B = "00000000-0000-7000-8000-0000000000ee";
    const AGENT_B: AgentRecord = {
      ...CLAUDE_AGENT,
      id: "00000000-0000-7000-8000-000000000ccc",
      project_id: PROJECT_B,
      name: "carol",
    };
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(AGENT_B);
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, OVER);
    state.transcripts[AGENT_B.id] = agentTurns(AGENT_B, 60);

    const view = render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "complete" },
    });
    await tick();
    expect(blockCount()).toBe(WINDOW);

    // Switch projects without remount: the cursor must reseed against the new
    // blocks array rather than carrying the prior index.
    await view.rerender({ projectId: PROJECT_B, agents: [AGENT_B], loadStatus: "complete" });
    await tick();

    expect(blockCount()).toBe(WINDOW);
    expect(screen.queryByText(`msg 0-${OVER - 1}`)).not.toBeNull();
    expect(screen.queryByText("msg 0-0")).toBeNull();
  });

  // A pane hides an agent on the SAME persistent component (it's keyed by pane
  // id, not roster), so the visible-agent set is a distinct identity axis. If it
  // weren't in the seed guard, the stale high cursor would slice the now-shorter
  // block list to empty — a blank pane.
  it("reseeds when a pane hides an agent, even if the oldest block is unchanged", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);
    // CLAUDE owns the oldest block (hour 0); CODEX's turns are newer and more
    // numerous, so hiding CODEX shrinks blocks far below the old cursor WITHOUT
    // changing blocks[0]'s key — the case a projectId+oldest-key guard misses.
    const claudeBlocks = WINDOW + 10; // > WINDOW, so its own tail is still windowed
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, claudeBlocks, 0);
    state.transcripts[CODEX_AGENT.id] = agentTurns(CODEX_AGENT, WINDOW * 4, 2);

    const view = render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT], loadStatus: "complete" },
    });
    await tick();
    expect(blockCount()).toBe(WINDOW); // cursor is high, against the full roster

    await view.rerender({ projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "complete" });
    await tick();

    // Reseeded against CLAUDE's shorter block list — bounded and non-blank, not
    // the empty slice a stale high cursor would produce.
    expect(blockCount()).toBe(WINDOW);
    expect(screen.queryByText(`msg 0-${claudeBlocks - 1}`)).not.toBeNull();
  });

  // Windowing slices whole RenderBlocks (not turns), so a fan-out — one prompt,
  // several agents answering in columns — is atomic and can't be split at the
  // window edge. This is the invariant the block-vs-turn design exists to
  // protect; assert it directly with a fan-out sitting on the boundary.
  it("keeps a fan-out block whole at the window boundary and counts it as one", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    await state.registerAgent(CODEX_AGENT);

    const SEND_F = "00000000-0000-7000-8000-0000000000f1";
    const fanoutTurns = (agent: AgentRecord): Turn[] => [
      {
        role: "user",
        turn_id: `fan-user-${agent.id}`,
        agent_id: agent.id,
        started_at: "2026-05-16T01:00:00Z",
        text: "compare your approaches",
        send_id: SEND_F,
      },
      {
        role: "agent",
        turn_id: `fan-agent-${agent.id}`,
        agent_id: agent.id,
        started_at: "2026-05-16T01:00:01Z",
        ended_at: "2026-05-16T01:00:30Z",
        status: "complete",
        send_id: SEND_F,
        items: [{ item_kind: "text", kind: "text", text: `fan reply ${agent.name}` }],
      },
    ];

    // WINDOW standalone (hour 0) + 1 fan-out (hour 1) + WINDOW-1 standalone
    // (hour 2): the fan-out lands at index WINDOW, i.e. exactly the first visible
    // block, with WINDOW-1 blocks after it filling out the window.
    state.transcripts[CLAUDE_AGENT.id] = [
      ...agentTurns(CLAUDE_AGENT, WINDOW, 0),
      ...fanoutTurns(CLAUDE_AGENT),
      ...agentTurns(CLAUDE_AGENT, WINDOW - 1, 2),
    ];
    state.transcripts[CODEX_AGENT.id] = fanoutTurns(CODEX_AGENT);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT, CODEX_AGENT], loadStatus: "complete" },
    });
    await tick();

    // The fan-out counts as one block toward the window, rendered whole (both
    // columns), and sits at the boundary: the block just before it is out.
    expect(blockCount()).toBe(WINDOW);
    expect(screen.queryAllByTestId("fanout-group").length).toBe(1);
    expect(screen.queryAllByTestId("fanout-column").length).toBe(2);
    expect(screen.queryByText("fan reply alice")).not.toBeNull();
    expect(screen.queryByText("fan reply bob")).not.toBeNull();
    expect(screen.queryByText(`msg 0-${WINDOW - 1}`)).toBeNull(); // block before the boundary
    expect(screen.queryByText(`msg 2-${WINDOW - 2}`)).not.toBeNull(); // newest, in window
  });

  // Upward reveal. The sentinel signals (and triggers) older history; it's
  // present while the window has a top to reveal (the windowed-off case; the
  // short-transcript test above covers its absence).
  it("shows the reveal sentinel while history is windowed off the top", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);

    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, OVER);
    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "complete" },
    });
    await tick();
    expect(screen.queryByTestId("reveal-sentinel")).not.toBeNull();
  });

  // Navigator jump: an addressed request re-pins the window cursor so the
  // target mounts. Scroll geometry is browser-tested (jsdom has no layout);
  // these cover the addressing, mounting, and consumption contract.
  it("a jump request re-pins the window to mount an off-window block, then is consumed", async () => {
    const state = await loadState();
    const jump = await import("$lib/state/transcriptJump.svelte");
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, OVER);

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT],
        loadStatus: "complete",
        paneId: "pane-x",
      },
    });
    await tick();
    expect(screen.queryByText("msg 0-0")).toBeNull();

    jump.requestJump(PROJECT_ID, "pane-x", `a:aturn-${CLAUDE_AGENT.id}-0-0`);
    await tick();
    await tick();

    // The tail window grew (target..tail all mounted) rather than re-pinning
    // to the tail, and the oldest message is in the DOM.
    expect(screen.queryByText("msg 0-0")).not.toBeNull();
    expect(blockCount()).toBe(OVER);
    expect(jump.jumpRequest.rowKey).toBeNull(); // consumed
  });

  it("ignores a request addressed to a different pane, leaving it pending", async () => {
    const state = await loadState();
    const jump = await import("$lib/state/transcriptJump.svelte");
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, OVER);

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT],
        loadStatus: "complete",
        paneId: "pane-x",
      },
    });
    await tick();

    jump.requestJump(PROJECT_ID, "pane-other", `a:aturn-${CLAUDE_AGENT.id}-0-0`);
    await tick();
    await tick();

    expect(blockCount()).toBe(WINDOW);
    // Pending for the addressed pane (which mounts on reveal), not consumed here.
    expect(jump.jumpRequest.rowKey).toBe(`a:aturn-${CLAUDE_AGENT.id}-0-0`);
  });

  it("consumes a stale key without moving the window", async () => {
    const state = await loadState();
    const jump = await import("$lib/state/transcriptJump.svelte");
    await state.registerAgent(CLAUDE_AGENT);
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, OVER);

    render(UnifiedTranscript, {
      props: {
        projectId: PROJECT_ID,
        agents: [CLAUDE_AGENT],
        loadStatus: "complete",
        paneId: "pane-x",
      },
    });
    await tick();

    jump.requestJump(PROJECT_ID, "pane-x", "a:no-such-turn");
    await tick();
    await tick();

    expect(blockCount()).toBe(WINDOW);
    expect(jump.jumpRequest.rowKey).toBeNull();
  });

  // Reaching the sentinel mounts the next older batch; repeating walks back to
  // the start, after which the sentinel is gone and further triggers are no-ops.
  it("reveals older blocks in batches and clamps at the top", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    // Not a multiple of BATCH above WINDOW, so the final batch overshoots and
    // must clamp to 0 rather than going negative.
    const TOTAL = WINDOW * 2 + 10;
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, TOTAL);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "complete" },
    });
    await tick();
    expect(blockCount()).toBe(WINDOW);

    let expected = WINDOW;
    while (expected < TOTAL) {
      fireIntersect();
      await tick();
      expected = Math.min(expected + BATCH, TOTAL); // clamps on the last batch
      expect(blockCount()).toBe(expected);
      await raf();
    }

    // Everything mounted → sentinel gone, further triggers are no-ops.
    expect(screen.queryByTestId("reveal-sentinel")).toBeNull();
    fireIntersect();
    await tick();
    expect(blockCount()).toBe(TOTAL);
  });

  // A trigger arriving mid-reveal (while the latch is held) must be REMEMBERED,
  // not dropped: the observer only re-fires on an intersection change, so a
  // dropped trigger would leave the window stuck. Fire twice synchronously — the
  // second lands while the first is in flight — and assert BOTH batches reveal.
  // Without coalescing only the first would (WINDOW + BATCH, not WINDOW + 2*BATCH).
  it("coalesces a trigger that arrives mid-reveal instead of dropping it", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    // Enough history for two full batches plus a margin, so neither batch clamps.
    state.transcripts[CLAUDE_AGENT.id] = agentTurns(CLAUDE_AGENT, WINDOW + 2 * BATCH + 5);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT], loadStatus: "complete" },
    });
    await tick();
    expect(blockCount()).toBe(WINDOW);

    fireIntersect();
    fireIntersect(); // second arrives while the first is still latched
    await raf(); // latch releases and replays the coalesced batch
    await tick();
    expect(blockCount()).toBe(WINDOW + 2 * BATCH);
  });
});

// The branch cue's whole claim is "this state is reachable and looks empty," so
// the state is built the way the app builds it: fork readiness arms the
// pending flag, `dispatchUserTurn` appends the optimistic user turn, and a real
// `turn_start` event appends the agent turn. Assigning `transcripts[id]` here
// would let the cue pass against a shape the dispatch path never produces —
// which is exactly how an earlier version of this test passed while the feature
// was broken.
describe("pending-branch notice", () => {
  const PARENT = CLAUDE_AGENT;
  const FORK_ID = "00000000-0000-7000-8000-000000000f0f";
  // The parent's own session — the lineage the fork record points back at.
  const PARENT_SESSION = "00000000-0000-7000-8000-000000000001";
  const FORK: AgentRecord = {
    id: FORK_ID,
    project_id: PROJECT_ID,
    name: "alice-fork",
    harness: "claude_code",
    session_locator: { uuid: "00000000-0000-7000-8000-0000000000f1" },
    model: null,
    effort: null,
    model_choices: [],
    effort_choices: [],
    compaction_limit: "1m",
    created_at: "2026-05-16T00:00:00Z",
    forked_from_session: PARENT_SESSION,
  };

  async function loadWorkspace() {
    return await import("$lib/state/workspace.svelte");
  }

  /// Drive the real fork-send: create the branch through the store, then send to
  /// it exactly as the compose bar does.
  async function forkAndSend(): Promise<void> {
    const state = await loadState();
    const ws = await loadWorkspace();
    await state.registerAgent(PARENT);
    ws.agentsByProject[PROJECT_ID] = [PARENT];
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "fork_agent") return FORK;
      if (cmd === "load_project_conversation") return { items: [], agents: [] };
      return null;
    });
    await ws.hydrateProject(PROJECT_ID);
    ws.installForkHistoryRefresh();
    await placeRegisteredFork(PARENT.id);
    ws.agentsByProject[PROJECT_ID] = [PARENT, FORK];
    await state.registerAgent(FORK);
    state.dispatchUserTurn(
      FORK.id,
      "user-turn-1",
      "branch and continue",
      [],
      "00000000-0000-7000-8000-000000000501",
      "2026-05-16T00:01:00Z",
    );
  }

  it("keeps explaining the branch through the whole first turn, naming its source", async () => {
    await forkAndSend();

    // Pane-scoped exactly as placement produces it: the fork alone, parent elsewhere.
    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [FORK], loadStatus: "complete" },
    });
    await tick();

    const notice = () => screen.queryByTestId("fork-pending-history");
    expect(notice()).not.toBeNull();
    // The parent lives in another pane; the cue must still name it.
    expect(notice()).toHaveTextContent("branched from");
    expect(notice()).toHaveTextContent("alice");
    expect(screen.queryByText(/no messages yet/i)).toBeNull();

    // The reply starts streaming — the interval the cue exists for.
    fireTo(`agent:${FORK.id}`, {
      type: "turn_start",
      turn_id: "fork-turn-1",
      message_id: "00000000-0000-7000-8000-000000000501",
      send_id: "00000000-0000-7000-8000-000000000501",
      started_at: "2026-05-16T00:01:01Z",
    });
    await tick();
    expect(notice()).not.toBeNull();

    fireTo(`agent:${FORK.id}`, {
      type: "content_chunk",
      turn_id: "fork-turn-1",
      kind: "text",
      text: "working on it",
    });
    await tick();
    expect(notice()).not.toBeNull();
  });

  it("stops explaining once the inherited history has actually loaded", async () => {
    await forkAndSend();

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [FORK], loadStatus: "complete" },
    });
    await tick();
    expect(screen.queryByTestId("fork-pending-history")).not.toBeNull();

    // Resolution goes through the real path: the first turn's terminal fires
    // the refresh hook, which re-reads the project conversation.
    fireTo(`agent:${FORK.id}`, {
      type: "turn_end",
      turn_id: "fork-turn-1",
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:01:05Z",
    });
    await waitFor(() => expect(screen.queryByTestId("fork-pending-history")).toBeNull());
  });

  it("names no source when the agent it branched from is gone", async () => {
    await forkAndSend();
    const ws = await loadWorkspace();
    // Parent deleted: the fork's lineage still points at a session nothing owns.
    ws.agentsByProject[PROJECT_ID] = [FORK];

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [FORK], loadStatus: "complete" },
    });
    await tick();

    const notice = screen.getByTestId("fork-pending-history");
    expect(notice).toHaveTextContent("is a branch");
    expect(notice).not.toHaveTextContent("branched from");
  });

  it("leaves an ordinary empty agent alone", async () => {
    const state = await loadState();
    await state.registerAgent(PARENT);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [PARENT], loadStatus: "complete" },
    });
    await tick();

    expect(screen.queryByTestId("fork-pending-history")).toBeNull();
    expect(screen.getByText(/no messages yet/i)).toBeInTheDocument();
  });
});

describe("compaction rows", () => {
  const COMPACT_SEND = "00000000-0000-7000-8000-00000000c001";
  const COMPACT_PENDING = "00000000-0000-7000-8000-00000000c002";
  const COMPACT_MESSAGE = "00000000-0000-7000-8000-00000000c003";
  const COMPACT_TURN = "00000000-0000-7000-8000-00000000c004";

  /// Register the agent and queue a compaction against it, with the IPC resolved
  /// so the receipt is recorded.
  async function queueCompaction(
    agent: AgentRecord = CLAUDE_AGENT,
  ): Promise<Awaited<ReturnType<typeof loadState>>> {
    const state = await loadState();
    await state.registerAgent(agent);
    invokeMock.mockResolvedValue(COMPACT_MESSAGE);
    await state.dispatchCompaction(agent.id, COMPACT_SEND, COMPACT_PENDING, "2026-05-16T00:00:05Z");
    return state;
  }

  it("renders a queued compaction as its own row, with a cancel that fires cancel_send", async () => {
    // A queued *send* hangs its affordance under the prompt the user typed. A
    // compaction has no prompt, so it stands alone — and cancelling it is the
    // only way to get rid of it before it starts.
    await queueCompaction();
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const queued = await screen.findByTestId("compaction-queued");
    expect(queued).toHaveTextContent(/compaction queued/i);

    invokeMock.mockClear();
    await fireEvent.click(within(queued).getByTestId("compaction-queued-cancel"));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith(
        "cancel_send",
        expect.objectContaining({ sendId: COMPACT_SEND }),
      ),
    );
  });

  it("replaces the queued row with a running one, then the compacted result", async () => {
    // The realistic sequence. `turn_start` is what puts the row in execution
    // order; the counts are what tell the user the action did something.
    await queueCompaction();
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await screen.findByTestId("compaction-queued");

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: COMPACT_TURN,
      message_id: COMPACT_MESSAGE,
      send_id: COMPACT_SEND,
      started_at: "2026-05-16T00:00:06Z",
    } as NormalizedEvent);
    await tick();

    expect(screen.queryByTestId("compaction-queued")).toBeNull();
    expect(await screen.findByTestId("compaction-turn")).toHaveTextContent(/compacting context/i);

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_end",
      turn_id: COMPACT_TURN,
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:00:07Z",
      usage: {
        input_tokens: 0,
        output_tokens: 0,
        context_input_tokens: 120_000,
        context_tokens_after_turn: 18_000,
        context_window: 200_000,
      },
    } as NormalizedEvent);
    await tick();

    const row = screen.getByTestId("compaction-turn");
    expect(row).toHaveTextContent(/context compacted/i);
    expect(within(row).getByTestId("compaction-turn-counts")).toHaveTextContent(
      "120k → 18k tokens",
    );
  });

  it("renders a completed Codex compaction as compacted, with no counts", async () => {
    // The adapter reports the compacted context's size for the bar, but
    // nothing measures the context before a Codex compaction, so the row has
    // no pair to show and is the label alone.
    await queueCompaction(CODEX_AGENT);
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CODEX_AGENT] } });
    await screen.findByTestId("compaction-queued");

    fireTo(`agent:${CODEX_AGENT.id}`, {
      type: "turn_start",
      turn_id: COMPACT_TURN,
      message_id: COMPACT_MESSAGE,
      send_id: COMPACT_SEND,
      started_at: "2026-05-16T00:00:06Z",
    } as NormalizedEvent);
    await tick();
    expect(await screen.findByTestId("compaction-turn")).toHaveTextContent(/compacting context/i);

    fireTo(`agent:${CODEX_AGENT.id}`, {
      type: "turn_end",
      turn_id: COMPACT_TURN,
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:00:07Z",
      usage: {
        input_tokens: 0,
        output_tokens: 0,
        context_tokens_after_turn: 9_686,
        context_window: 258_400,
      },
    } as NormalizedEvent);
    await tick();

    const row = screen.getByTestId("compaction-turn");
    expect(within(row).getByTestId("compaction-turn-label")).toHaveTextContent(
      /^Context compacted$/,
    );
    expect(within(row).queryByTestId("compaction-turn-counts")).toBeNull();
  });

  it("finishes a Codex compaction without rereading history, and a reply queued behind it shows once", async () => {
    // A project with only a Codex agent, and the fingerprint the backend
    // returns for one: not refreshable, not statted. After a compaction the
    // row is the record, so nothing rereads the history. A reread would also
    // be unsafe here: a Codex reply is matched to its saved copy only when it
    // ends, so a reread while the queued reply streams would show it twice.
    const codex: AgentRecord = {
      ...CODEX_AGENT,
      session_locator: {
        codex: { thread_id: "019a0000-0000-7000-8000-000000000c0d", partition_date: "2026-05-16" },
      },
    };
    const QUEUED_SEND = "00000000-0000-7000-8000-00000000c005";
    const QUEUED_MESSAGE = "00000000-0000-7000-8000-00000000c006";
    const QUEUED_TURN = "00000000-0000-7000-8000-00000000c007";
    const state = await loadState();
    const ws = await import("$lib/state/workspace.svelte");
    await state.registerAgent(codex);
    ws.agentsByProject[PROJECT_ID] = [codex];
    let loads = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "project_session_fingerprints") {
        return [{ agent_id: codex.id, refresh_capable: false, fingerprint: null }];
      }
      if (cmd === "load_project_conversation") {
        loads += 1;
        return { items: [], agents: [] };
      }
      if (cmd === "compact_agent") return COMPACT_MESSAGE;
      return null;
    });
    await ws.hydrateProject(PROJECT_ID);
    ws.installForkHistoryRefresh();
    expect(loads).toBe(1);

    render(UnifiedTranscript, {
      props: { projectId: PROJECT_ID, agents: [codex], loadStatus: "complete" },
    });
    await state.dispatchCompaction(codex.id, COMPACT_SEND, COMPACT_PENDING, "2026-05-16T00:00:05Z");
    fireTo(`agent:${codex.id}`, {
      type: "turn_start",
      turn_id: COMPACT_TURN,
      message_id: COMPACT_MESSAGE,
      send_id: COMPACT_SEND,
      started_at: "2026-05-16T00:00:06Z",
    } as NormalizedEvent);
    // The message the user sends while the compaction runs queues behind it.
    state.dispatchUserTurn(
      codex.id,
      "user-after-compaction",
      "what was the code word?",
      [],
      QUEUED_SEND,
      "2026-05-16T00:00:06Z",
    );
    state.recordSendAccepted(codex.id, "user-after-compaction", QUEUED_MESSAGE);
    fireTo(`agent:${codex.id}`, {
      type: "turn_end",
      turn_id: COMPACT_TURN,
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:00:08Z",
    } as NormalizedEvent);
    await waitFor(() =>
      expect(screen.getByTestId("compaction-turn-label")).toHaveTextContent(/^Context compacted$/),
    );

    // The queued reply runs, streams and ends.
    fireTo(`agent:${codex.id}`, {
      type: "turn_start",
      turn_id: QUEUED_TURN,
      message_id: QUEUED_MESSAGE,
      send_id: QUEUED_SEND,
      started_at: "2026-05-16T00:00:09Z",
    } as NormalizedEvent);
    fireTo(`agent:${codex.id}`, {
      type: "content_chunk",
      turn_id: QUEUED_TURN,
      kind: "text",
      text: "The code word is heron.",
    } as NormalizedEvent);
    fireTo(`agent:${codex.id}`, {
      type: "turn_end",
      turn_id: QUEUED_TURN,
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:00:10Z",
      hydration_key: "019a0000-0000-7000-8000-0000000000e1",
    } as NormalizedEvent);
    // Let any history read the two terminals could start run to completion.
    for (let i = 0; i < 20; i += 1) {
      await tick();
      await new Promise((r) => setTimeout(r, 1));
    }

    expect(loads).toBe(1);
    expect(screen.getAllByTestId("compaction-turn")).toHaveLength(1);
    expect(screen.getAllByText("what was the code word?")).toHaveLength(1);
    expect(screen.getAllByText("The code word is heron.")).toHaveLength(1);
  });

  it("shows the harness's own reason when a compaction is refused", async () => {
    // The whole point of reading the harness's verdict rather than its exit
    // code: "Not enough messages to compact" is actionable, "it failed" is not.
    await queueCompaction();
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await screen.findByTestId("compaction-queued");

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: COMPACT_TURN,
      message_id: COMPACT_MESSAGE,
      send_id: COMPACT_SEND,
      started_at: "2026-05-16T00:00:06Z",
    } as NormalizedEvent);
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_end",
      turn_id: COMPACT_TURN,
      outcome: {
        status: "failed",
        kind: "harness_error",
        message: "Not enough messages to compact.",
      },
      ended_at: "2026-05-16T00:00:07Z",
    } as NormalizedEvent);
    await tick();

    const row = await screen.findByTestId("compaction-turn");
    expect(row).toHaveTextContent(/not enough messages to compact/i);
    // A refused compaction withholds usage entirely, so there is nothing to show.
    expect(within(row).queryByTestId("compaction-turn-counts")).toBeNull();
  });

  it("still shows counts on a compaction that worked and then exited badly", async () => {
    // The row must not say "failed" with no numbers while the sidebar bar drops
    // on the very usage it is hiding — that reads as a contradiction.
    await queueCompaction();
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await screen.findByTestId("compaction-queued");

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: COMPACT_TURN,
      message_id: COMPACT_MESSAGE,
      send_id: COMPACT_SEND,
      started_at: "2026-05-16T00:00:06Z",
    } as NormalizedEvent);
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_end",
      turn_id: COMPACT_TURN,
      outcome: { status: "failed", kind: "harness_error", message: "exited with code 1" },
      ended_at: "2026-05-16T00:00:07Z",
      usage: {
        input_tokens: 0,
        output_tokens: 0,
        context_input_tokens: 120_000,
        context_tokens_after_turn: 18_000,
        context_window: 200_000,
      },
    } as NormalizedEvent);
    await tick();

    const row = await screen.findByTestId("compaction-turn");
    expect(row).toHaveTextContent(/exited with code 1/i);
    expect(within(row).getByTestId("compaction-turn-counts")).toHaveTextContent(
      "120k → 18k tokens",
    );
  });

  it("leaves nothing behind when a queued compaction is cancelled", async () => {
    // Decision 8: nothing ran, and there is no prompt for a cancelled row to sit
    // under. A cancelled queued *send* does render one — the difference is
    // deliberate.
    await queueCompaction();
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await screen.findByTestId("compaction-queued");

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "message_cancelled",
      message_id: COMPACT_MESSAGE,
      send_id: COMPACT_SEND,
      agent_id: CLAUDE_AGENT.id,
      at: "2026-05-16T00:00:07Z",
    } as NormalizedEvent);
    await tick();

    expect(screen.queryByTestId("compaction-queued")).toBeNull();
    expect(screen.queryByTestId("compaction-turn")).toBeNull();
    expect(screen.queryAllByTestId("turn")).toHaveLength(0);
  });

  it("offers a send-scoped cancel while it is running", async () => {
    // Decision 1: a compaction is cancellable on its own terms. Without this the
    // only way to stop one is "Stop agent", which also discards everything else
    // queued for that agent.
    await queueCompaction();
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await screen.findByTestId("compaction-queued");

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: COMPACT_TURN,
      message_id: COMPACT_MESSAGE,
      send_id: COMPACT_SEND,
      started_at: "2026-05-16T00:00:06Z",
    } as NormalizedEvent);
    await tick();

    invokeMock.mockClear();
    await fireEvent.click(screen.getByTestId("turn-live-control"));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith(
        "cancel_send",
        expect.objectContaining({ sendId: COMPACT_SEND }),
      ),
    );
  });

  it("shows the cost and model of a compaction that spent real money", async () => {
    // A compaction bills like any other turn. The accepted limitation is that
    // cost is lost after a restart, not that it never appears.
    await queueCompaction();
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await screen.findByTestId("compaction-queued");

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_start",
      turn_id: COMPACT_TURN,
      message_id: COMPACT_MESSAGE,
      send_id: COMPACT_SEND,
      started_at: "2026-05-16T00:00:06Z",
    } as NormalizedEvent);
    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "turn_end",
      turn_id: COMPACT_TURN,
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:00:07Z",
      usage: {
        input_tokens: 0,
        output_tokens: 0,
        context_input_tokens: 120_000,
        context_tokens_after_turn: 18_000,
        context_window: 200_000,
        total_cost_usd: 0.42,
      },
      spend: { real_spend: true, is_overage: true, overage_resets_at: null },
      model: "claude-sonnet-4-6",
    } as NormalizedEvent);
    await tick();

    expect(await screen.findByTestId("message-cost")).toHaveTextContent("0.4200");
    expect(screen.getByTestId("message-overage")).toBeInTheDocument();
    expect(screen.getByTestId("message-model")).toHaveTextContent("claude-sonnet-4-6");
    // The model and timestamp are revealed on hover/focus of the row's `group`.
    // jsdom cannot compute that style, so assert the hook is wired — without the
    // class those details render into the DOM and can never be shown.
    expect(screen.getByTestId("compaction-turn").closest("[data-testid='turn']")).toHaveClass(
      "group",
    );
  });

  it("renders an IPC refusal as a compaction row, not a bare failed response", async () => {
    // The likeliest first interaction: the menu is offered on a brand-new agent,
    // and the backend correctly refuses with "send it a message first". That
    // refusal must not look like the CLI crashed.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    invokeMock.mockRejectedValue(new Error("alice has no conversation to compact yet"));
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    await state.dispatchCompaction(
      CLAUDE_AGENT.id,
      COMPACT_SEND,
      COMPACT_PENDING,
      "2026-05-16T00:00:05Z",
    );
    await tick();

    const row = await screen.findByTestId("compaction-turn");
    expect(row).toHaveTextContent(/no conversation to compact/i);
    expect(screen.queryByTestId("compaction-queued")).toBeNull();
  });

  it("renders one failed row when the whole sequence beats the IPC reply", async () => {
    // The pre-receipt race: `message_failed` can land before `compact_agent`
    // resolves, so the entry it prunes has no `message_id` yet. One row, not two,
    // and not a stranded queued row.
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    let resolveIpc: (id: string) => void = () => {};
    // Only the compaction request is held; the transcript's own pin load on
    // mount must not claim the resolver.
    invokeMock.mockImplementation(async (cmd: string) =>
      cmd === "compact_agent" ? await new Promise<string>((res) => (resolveIpc = res)) : null,
    );
    const inFlight = state.dispatchCompaction(
      CLAUDE_AGENT.id,
      COMPACT_SEND,
      COMPACT_PENDING,
      "2026-05-16T00:00:05Z",
    );
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    await screen.findByTestId("compaction-queued");

    fireTo(`agent:${CLAUDE_AGENT.id}`, {
      type: "message_failed",
      message_id: COMPACT_MESSAGE,
      send_id: COMPACT_SEND,
      agent_id: CLAUDE_AGENT.id,
      error: "the harness declined to compact this conversation",
      at: "2026-05-16T00:00:06Z",
    } as NormalizedEvent);
    resolveIpc(COMPACT_MESSAGE);
    await inFlight;
    await tick();

    expect(screen.queryByTestId("compaction-queued")).toBeNull();
    const rows = screen.getAllByTestId("compaction-turn");
    expect(rows).toHaveLength(1);
    expect(rows[0]).toHaveTextContent(/declined to compact/i);
  });
});

describe("UnifiedTranscript — code review cards", () => {
  const REVIEW_FACET = {
    facet_kind: "findings",
    level: "low",
    findings: [
      {
        file: "src/app.py",
        line: 12,
        summary: "Off-by-one in the loop bound.",
        short_summary: "Off-by-one in loop bound",
        failure_scenario: "Drops the last item.",
        category: "correctness",
        verdict: "CONFIRMED",
        outcome: null,
      },
    ],
    text: "REVIEW MARKDOWN",
  } as const;

  function agentTurnEls(): HTMLElement[] {
    return screen.getAllByTestId("turn").filter((el) => el.getAttribute("data-role") === "agent");
  }

  it("renders a live review as a card, keeps it when collapsed, and copies it", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });
    const channel = `agent:${CLAUDE_AGENT.id}`;

    fireTo(channel, {
      type: "turn_start",
      turn_id: "turn-r",
      message_id: "msg-r",
      send_id: "msg-r",
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(channel, { type: "content_chunk", turn_id: "turn-r", kind: "text", text: "Intro." });
    fireTo(channel, {
      type: "tool_started",
      turn_id: "turn-r",
      tool_use_id: "toolu_review",
      kind: "builtin",
      name: "ReportFindings",
      input: {},
      facet: { ...REVIEW_FACET, findings: [...REVIEW_FACET.findings] },
    });
    // The input is complete at start, so the card shows before the result.
    await waitFor(() => expect(screen.getByTestId("findings-card")).toBeInTheDocument());

    fireTo(channel, {
      type: "tool_completed",
      turn_id: "turn-r",
      tool_use_id: "toolu_review",
      output: "1 finding reported.",
      is_error: false,
    });
    fireTo(channel, { type: "content_chunk", turn_id: "turn-r", kind: "text", text: "\n\nack" });
    fireTo(channel, {
      type: "turn_end",
      turn_id: "turn-r",
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:00:05Z",
    });

    await waitFor(() => expect(screen.queryByTestId("turn-working")).toBeNull());
    const turn = agentTurnEls()[0]!;
    expect(within(turn).getByTestId("findings-card")).toBeInTheDocument();
    expect(within(turn).getAllByTestId("finding-toggle")).toHaveLength(1);
    expect(within(turn).queryByTestId("turn-tool")).toBeNull();

    // The last-answer-block copy (the default mode) keeps the review the
    // closing text refers to.
    copyTextMock.mockClear();
    await fireEvent.click(turn.querySelector('[data-testid="message-copy"]')!);
    expect(copyTextMock).toHaveBeenCalledWith("REVIEW MARKDOWN\n\nack");

    // Collapsing to the final answer keeps the card, without row expansion,
    // and the review is not counted as a hidden tool call.
    await fireEvent.click(within(turn).getByTestId("turn-preview-toggle"));
    await waitFor(() => expect(within(turn).queryByTestId("finding-toggle")).toBeNull());
    expect(within(turn).getByTestId("findings-card")).toBeInTheDocument();
    expect(within(turn).queryByText("Intro.")).toBeNull();
    expect(within(turn).queryByTestId("hidden-items-indicator")).toBeNull();
  });

  function seedOlderReviewOnly(
    state: Awaited<ReturnType<typeof loadState>>,
    findings: (typeof REVIEW_FACET)["findings"][number][],
  ): void {
    const at = (s: number): string => `2026-05-16T00:00:${String(s).padStart(2, "0")}Z`;
    {
      state.transcripts[CLAUDE_AGENT.id] = [
        {
          role: "user",
          turn_id: "u-old",
          agent_id: CLAUDE_AGENT.id,
          send_id: "send-old",
          started_at: at(0),
          text: "review it",
        },
        {
          role: "agent",
          turn_id: "a-old",
          agent_id: CLAUDE_AGENT.id,
          send_id: "send-old",
          started_at: at(1),
          ended_at: at(2),
          status: "complete",
          items: [
            {
              item_kind: "tool",
              tool_use_id: "t-review",
              kind: "builtin",
              name: "ReportFindings",
              input: {},
              facet: { ...REVIEW_FACET, findings: [...findings] },
              output: "reported",
              is_error: false,
              started_at: at(1),
              completed_at: at(2),
            },
          ],
        },
        ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS, 3),
      ];
    }
  }

  it("lets a short, older review-only response expand so its finding details stay reachable", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedOlderReviewOnly(state, [...REVIEW_FACET.findings]);
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const older = agentTurnEls()[0]!;
    expect(within(older).queryByTestId("finding-toggle")).toBeNull();
    // The review is not a hidden tool call, so no "N tool calls" label…
    expect(within(older).queryByTestId("hidden-items-indicator")).toBeNull();
    // …but its finding details are hidden, so the response can expand.
    const toggle = within(older).getByTestId("turn-preview-toggle");
    expect(toggle).toHaveAttribute("aria-label", "Expand");
    await fireEvent.click(toggle);
    await fireEvent.click(await within(older).findByTestId("finding-toggle"));
    expect(within(older).getByTestId("finding-scenario")).toHaveTextContent("Drops the last item.");
  });

  it("offers no expand for an older review with no findings", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    seedOlderReviewOnly(state, []);
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const older = agentTurnEls()[0]!;
    expect(within(older).getByTestId("findings-card")).toBeInTheDocument();
    expect(within(older).queryByTestId("turn-preview-toggle")).toBeNull();
  });

  it("shows an older clipped response's review card and counts only other tools as hidden", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    const at = (s: number): string => `2026-05-16T00:00:${String(s).padStart(2, "0")}Z`;
    state.transcripts[CLAUDE_AGENT.id] = [
      {
        role: "user",
        turn_id: "u-old",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-old",
        started_at: at(0),
        text: "review it",
      },
      {
        role: "agent",
        turn_id: "a-old",
        agent_id: CLAUDE_AGENT.id,
        send_id: "send-old",
        started_at: at(1),
        ended_at: at(2),
        status: "complete",
        items: [
          {
            item_kind: "tool",
            tool_use_id: "t-bash",
            kind: "builtin",
            name: "Bash",
            input: { command: "git diff" },
            facet: { facet_kind: "shell", command: "git diff", cwd: null },
            output: "diff",
            is_error: false,
            started_at: at(1),
            completed_at: at(1),
          },
          {
            item_kind: "tool",
            tool_use_id: "t-review",
            kind: "builtin",
            name: "ReportFindings",
            input: {},
            facet: { ...REVIEW_FACET, findings: [...REVIEW_FACET.findings] },
            output: "1 finding reported.",
            is_error: false,
            started_at: at(2),
            completed_at: at(2),
          },
          { item_kind: "text", kind: "text", text: "Listed above." },
        ],
      },
      ...paddingSends(CLAUDE_AGENT, EXPANDED_RECENT_SENDS, 3),
    ];
    setProjectCompact(PROJECT_ID, true);

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    const older = agentTurnEls()[0]!;
    expect(within(older).getByTestId("findings-card")).toBeInTheDocument();
    expect(within(older).queryByTestId("finding-toggle")).toBeNull();
    expect(within(older).getByText("Listed above.")).toBeInTheDocument();
    expect(within(older).getByTestId("hidden-items-indicator")).toHaveTextContent("1 tool call");
  });
});

describe("a send another client made", () => {
  const ORCHESTRATOR_SEND = "00000000-0000-7000-8000-0000000000c1";
  const ORCHESTRATOR_MESSAGE = "00000000-0000-7000-8000-0000000000c2";
  const channel = `agent:${CLAUDE_AGENT.id}`;

  it("queued behind a running turn shows as queued, cancels like the user's own, and clears", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    fireTo(channel, {
      type: "turn_start",
      turn_id: "turn-running",
      message_id: "msg-running",
      send_id: SEND_1,
      started_at: "2026-05-16T00:00:00Z",
    });
    fireTo(channel, {
      type: "send_accepted",
      message_id: ORCHESTRATOR_MESSAGE,
      send_id: ORCHESTRATOR_SEND,
      text: "from the orchestrator",
      at: "2026-05-16T00:00:01Z",
    });

    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    expect(screen.getByText("from the orchestrator")).toBeInTheDocument();
    const queued = screen.getByTestId("turn-queued");
    expect(queued).toHaveTextContent("Queued");
    await fireEvent.click(within(queued).getByTestId("turn-live-control"));
    expect(invokeMock).toHaveBeenCalledWith(
      "cancel_send",
      expect.objectContaining({ sendId: ORCHESTRATOR_SEND, recipients: [CLAUDE_AGENT.id] }),
    );

    fireTo(channel, {
      type: "message_cancelled",
      message_id: ORCHESTRATOR_MESSAGE,
      send_id: ORCHESTRATOR_SEND,
      agent_id: CLAUDE_AGENT.id,
      at: "2026-05-16T00:00:02Z",
    });
    await tick();
    expect(screen.queryByTestId("turn-queued")).toBeNull();
    expect(screen.getAllByText("from the orchestrator")).toHaveLength(1);
  });

  it("renders one user row when its user_message and turn_start follow", async () => {
    const state = await loadState();
    await state.registerAgent(CLAUDE_AGENT);
    render(UnifiedTranscript, { props: { projectId: PROJECT_ID, agents: [CLAUDE_AGENT] } });

    fireTo(channel, {
      type: "send_accepted",
      message_id: ORCHESTRATOR_MESSAGE,
      send_id: ORCHESTRATOR_SEND,
      text: "from the orchestrator",
      at: "2026-05-16T00:00:01Z",
    });
    fireTo(channel, {
      type: "user_message",
      send_id: ORCHESTRATOR_SEND,
      text: "from the orchestrator",
      at: "2026-05-16T00:00:02Z",
    });
    fireTo(channel, {
      type: "turn_start",
      turn_id: "turn-orchestrated",
      message_id: ORCHESTRATOR_MESSAGE,
      send_id: ORCHESTRATOR_SEND,
      started_at: "2026-05-16T00:00:02Z",
    });
    await tick();

    expect(screen.getAllByText("from the orchestrator")).toHaveLength(1);
    expect(screen.queryByTestId("turn-queued")).toBeNull();
    expect(screen.getByTestId("turn-working")).toBeInTheDocument();
  });
});
