import { expect, test, vi } from "vitest";
import { page } from "vitest/browser";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => null),
  convertFileSrc: (p: string) => `asset://localhost/${p}`,
}));
vi.mock("$lib/native", () => ({ copyText: vi.fn(async () => undefined) }));
vi.mock("$lib/state/workspace.svelte", () => ({
  removeAgent: vi.fn(async () => undefined),
  renameAgent: vi.fn(async () => undefined),
  reorderAgents: vi.fn(async () => undefined),
  retryAgentHistory: vi.fn(async () => undefined),
  setAgentSelection: vi.fn(async () => undefined),
  forkAgentWithoutSending: vi.fn(async () => undefined),
  historyRetryBlock: () => null,
  projects: { list: [] },
  conversations: {},
  agentsByProject: {},
}));

import { render } from "vitest-browser-svelte";
import SidebarHost from "./SidebarHost.svelte";
import { PROJECT_ID, ALICE } from "./fixtures";
import type { AgentRecord } from "$lib/types";
import { transcripts } from "$lib/state/index.svelte";
import { layout } from "$lib/layout.svelte";

function note(model: string): string {
  return `Codex may replace older messages with a summary on the next message: the conversation is 400k tokens, and the limit on ${model} is 258K.`;
}

/// A Codex agent whose conversation is past the other model's limit, in a
/// sidebar of the minimum width against the window's right edge.
async function renderDocked(model_choices: string[]): Promise<void> {
  await page.viewport(900, 600);
  layout.agentsSidebarWidth = 200;
  const agent: AgentRecord = {
    ...ALICE,
    harness: "codex",
    model: "gpt-6.2-sol",
    effort: "high",
    model_choices,
    effort_choices: ["high"],
    compaction_limit: "auto",
  };
  transcripts[agent.id] = [
    {
      role: "agent",
      turn_id: "t1",
      agent_id: agent.id,
      started_at: "2026-05-16T00:00:00Z",
      ended_at: "2026-05-16T00:00:01Z",
      status: "complete",
      items: [],
      usage: {
        input_tokens: 10,
        output_tokens: 5,
        context_tokens_after_turn: 400_000,
        context_window: 475_000,
      },
    },
  ];
  render(SidebarHost, { projectId: PROJECT_ID, agents: [agent], dockRight: true });
  await expect.element(page.getByTestId("agent-model-chip")).toBeInTheDocument();
}

/// Each line of the element's text, so text cut off by a box counts as outside
/// it. Text nodes only, because a tooltip's arrow is drawn outside its box.
function lineRects(element: HTMLElement): DOMRect[] {
  const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
  const rects: DOMRect[] = [];
  while (walker.nextNode() !== null) {
    const range = document.createRange();
    range.selectNodeContents(walker.currentNode);
    rects.push(...range.getClientRects());
  }
  return rects;
}

/// Every line of `text` is inside `surface`, and `surface` is inside the window.
function showsWhole(surface: HTMLElement, text: HTMLElement): boolean {
  const box = surface.getBoundingClientRect();
  const inWindow =
    box.left >= 0 &&
    box.top >= 0 &&
    box.right <= window.innerWidth &&
    box.bottom <= window.innerHeight;
  const lines = lineRects(text);
  return (
    inWindow &&
    lines.length > 0 &&
    lines.every(
      (line) =>
        line.left >= box.left - 1 &&
        line.right <= box.right + 1 &&
        line.top >= box.top - 1 &&
        line.bottom <= box.bottom + 1,
    )
  );
}

test("the two-choice control's tooltip wraps its note inside the window", async () => {
  await renderDocked(["gpt-6.2-sol", "gpt-6.3-astra"]);
  await page.getByTestId("agent-model-chip").hover();
  const tooltip = page.getByTestId("tooltip-content");
  await expect.element(tooltip, { timeout: 5000 }).toHaveTextContent(note("GPT-6.3 Astra"));

  const element = tooltip.element() as HTMLElement;
  await expect.poll(() => showsWhole(element, element)).toBe(true);
  expect(element.getBoundingClientRect().width).toBeLessThan(400);
});

test("the menu wraps its note inside the window", async () => {
  await renderDocked(["gpt-6.2-sol", "gpt-6.3-astra", "gpt-6-luna"]);
  await page.getByTestId("agent-model-chip").click();
  const menu = page.getByTestId("agent-model-menu");
  await expect.element(menu).toBeInTheDocument();
  const surface = menu.element() as HTMLElement;

  for (const [model, label] of [
    ["gpt-6.3-astra", "GPT-6.3 Astra"],
    ["gpt-6-luna", "GPT-6 Luna"],
  ] as const) {
    const item = page.getByTestId(`agent-model-option-${model}`);
    await expect.element(item).toHaveTextContent(note(label));
    await expect.poll(() => showsWhole(surface, item.element() as HTMLElement)).toBe(true);
  }
  expect(surface.getBoundingClientRect().width).toBeLessThan(400);
});
