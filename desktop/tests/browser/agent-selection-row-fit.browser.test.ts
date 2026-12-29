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
import { layout } from "$lib/layout.svelte";

/// The default and minimum agent-sidebar widths.
const DEFAULT_WIDTH = 280;
const MIN_WIDTH = 200;

const CLAUDE: AgentRecord = {
  ...ALICE,
  model: "opus",
  effort: "xhigh",
  model_choices: ["fable", "opus"],
  effort_choices: ["xhigh", "medium"],
  compaction_limit: "1m",
};
const CODEX: AgentRecord = {
  ...CLAUDE,
  harness: "codex",
  model: "gpt-6.2-sol",
  model_choices: ["gpt-6.2-sol", "gpt-6.3-astra"],
  compaction_limit: "auto",
};
/// The longest label each control can show for a model the picker offers.
const WIDEST: AgentRecord = {
  ...CODEX,
  model: "gpt-6.3-astra",
  effort: "medium",
  compaction_limit: "828k",
};

async function controlsAt(width: number, agent: AgentRecord): Promise<HTMLElement[]> {
  await page.viewport(1600, 900);
  layout.agentsSidebarWidth = width;
  render(SidebarHost, { projectId: PROJECT_ID, agents: [agent] });
  await expect.element(page.getByTestId("agent-limit-chip")).toBeInTheDocument();
  return ["model", "effort", "limit"].map(
    (axis) => page.getByTestId(`agent-${axis}-chip`).element() as HTMLElement,
  );
}

function lineCount(controls: HTMLElement[]): number {
  return new Set(controls.map((control) => Math.round(control.getBoundingClientRect().top))).size;
}

/// Every control shows its whole label and stays inside the card.
function allWhole(controls: HTMLElement[]): boolean {
  const row = page.getByTestId("agent-selection").element().getBoundingClientRect();
  return controls.every((control) => {
    const label = control.querySelector("span.truncate") as HTMLElement;
    const box = control.getBoundingClientRect();
    return label.scrollWidth <= label.clientWidth && box.left >= row.left && box.right <= row.right;
  });
}

test.each([
  ["Claude Code", CLAUDE],
  ["Codex", CODEX],
])("the three controls of a %s card share a line at the default width", async (_name, agent) => {
  const controls = await controlsAt(DEFAULT_WIDTH, agent);
  expect(lineCount(controls)).toBe(1);
  expect(allWhole(controls)).toBe(true);
});

test.each([
  ["Claude Code", CLAUDE],
  ["Codex", CODEX],
  ["the widest", WIDEST],
])("the three controls of %s card wrap whole at the minimum width", async (_name, agent) => {
  const controls = await controlsAt(MIN_WIDTH, agent);
  expect(lineCount(controls)).toBe(2);
  expect(allWhole(controls)).toBe(true);
});

test("the widest labels are whole at the default width", async () => {
  // They fill the line to within a pixel or two, so the font decides whether the
  // last control wraps.
  expect(allWhole(await controlsAt(DEFAULT_WIDTH, WIDEST))).toBe(true);
});
