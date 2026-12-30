import { beforeEach, expect, test, vi } from "vitest";
import { page, userEvent } from "vitest/browser";

const { setAgentSelection } = vi.hoisted(() => ({
  setAgentSelection: vi.fn(async () => undefined),
}));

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
  setAgentSelection,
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

const CLAUDE: AgentRecord = {
  ...ALICE,
  model: "sonnet",
  effort: "high",
  model_choices: ["sonnet"],
  effort_choices: ["high"],
  compaction_limit: "1m",
};

beforeEach(() => {
  setAgentSelection.mockClear();
});

function replyWith(tokens: number): void {
  transcripts[CLAUDE.id] = [
    {
      role: "agent",
      turn_id: `t-${tokens}`,
      agent_id: CLAUDE.id,
      started_at: "2026-05-16T00:00:00Z",
      ended_at: "2026-05-16T00:00:01Z",
      status: "complete",
      items: [],
      usage: {
        input_tokens: 10,
        output_tokens: 5,
        context_tokens_after_turn: tokens,
        context_window: 1_000_000,
      },
    },
  ];
}

/// A sidebar of the minimum width against the window's right edge.
async function renderDocked(tokens: number): Promise<void> {
  await page.viewport(900, 600);
  layout.agentsSidebarWidth = 200;
  replyWith(tokens);
  render(SidebarHost, { projectId: PROJECT_ID, agents: [CLAUDE], dockRight: true });
  await expect.element(page.getByTestId("agent-limit-chip")).toBeInTheDocument();
}

function focusedOption(): string | undefined {
  return (document.activeElement as HTMLElement | null)?.dataset.testid;
}

function insideWindow(element: Element): boolean {
  const box = element.getBoundingClientRect();
  return (
    box.width > 0 &&
    box.left >= 0 &&
    box.top >= 0 &&
    box.right <= window.innerWidth &&
    box.bottom <= window.innerHeight
  );
}

test("Enter saves nothing when a reply makes the focused option unavailable", async () => {
  await renderDocked(120_000);
  (page.getByTestId("agent-limit-chip").element() as HTMLElement).focus();
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByTestId("agent-limit-menu")).toBeInTheDocument();
  await userEvent.keyboard("{ArrowDown}");
  await expect.poll(focusedOption).toBe("agent-limit-option-300k");

  replyWith(320_000);
  await expect
    .element(page.getByTestId("agent-limit-option-300k"))
    .toHaveTextContent("300K · Would compact now");
  await userEvent.keyboard("{Enter}");

  expect(focusedOption()).toBe("agent-limit-option-300k");
  expect(setAgentSelection).not.toHaveBeenCalled();
});

test("the menu and an unavailable option's tooltip stay inside the window", async () => {
  await renderDocked(420_000);
  await page.getByTestId("agent-limit-chip").click();
  const menu = page.getByTestId("agent-limit-menu");
  await expect.element(menu).toBeInTheDocument();
  const widest = page.getByTestId("agent-limit-option-auto");
  await expect.element(widest).toHaveTextContent("Auto (400K) · Would compact now");

  await expect.poll(() => insideWindow(menu.element())).toBe(true);
  const option = widest.element() as HTMLElement;
  expect(option.scrollWidth).toBeLessThanOrEqual(option.clientWidth);

  await widest.hover({ force: true });
  const tooltip = page.getByTestId("tooltip-content");
  await expect
    .element(tooltip, { timeout: 5000 })
    .toHaveTextContent("The conversation is 420k tokens.");
  await expect.poll(() => insideWindow(tooltip.element())).toBe(true);
});
