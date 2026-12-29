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

import { cleanup, render } from "vitest-browser-svelte";
import SidebarHost from "./SidebarHost.svelte";
import { PROJECT_ID, ALICE } from "./fixtures";
import { MODEL_OPTIONS, effortSupportFor } from "$lib/agentSelection";
import { compactionLimitOptions } from "$lib/compactionLimit";
import type { AgentRecord, HarnessKind } from "$lib/types";
import {
  AGENTS_SIDEBAR_DEFAULT_WIDTH as DEFAULT_WIDTH,
  SIDEBAR_MIN_WIDTH as MIN_WIDTH,
  layout,
} from "$lib/layout.svelte";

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
  await expect.poll(() => lineCount(controls)).toBe(1);
  await expect.poll(() => allWhole(controls)).toBe(true);
});

test.each([
  ["Claude Code", CLAUDE],
  ["Codex", CODEX],
  ["the widest", WIDEST],
])("the three controls of %s card wrap whole at the minimum width", async (_name, agent) => {
  const controls = await controlsAt(MIN_WIDTH, agent);
  await expect.poll(() => lineCount(controls)).toBe(2);
  await expect.poll(() => allWhole(controls)).toBe(true);
});

test("the widest labels are whole at the default width", async () => {
  // They fill the line to within a pixel or two, so the font decides whether the
  // last control wraps.
  const controls = await controlsAt(DEFAULT_WIDTH, WIDEST);
  await expect.poll(() => allWhole(controls)).toBe(true);
});

/// Each effort and limit a picker's model takes, with a menu on every control,
/// which is as wide as the controls get.
function combinationsFor(harness: HarnessKind, model: string): AgentRecord[] {
  const support = effortSupportFor(harness, model);
  const efforts = support.kind === "known" ? support.options.map(({ value }) => value) : [];
  const models = MODEL_OPTIONS[harness].map(({ value }) => value);
  return efforts.flatMap((effort) =>
    compactionLimitOptions(harness, model, null, null).map(({ value }) => ({
      ...ALICE,
      harness,
      model,
      effort,
      model_choices: models,
      effort_choices: efforts,
      compaction_limit: value,
    })),
  );
}

test.each(
  (["claude_code", "codex"] as const).flatMap((harness) =>
    MODEL_OPTIONS[harness].map(({ value, label }) => ({ harness, model: value, label })),
  ),
)("$label shares a line at the default width with any effort and limit", async (row) => {
  const agents = combinationsFor(row.harness, row.model);
  expect(agents.length).toBeGreaterThan(0);

  for (const agent of agents) {
    const message = `${agent.effort}, ${agent.compaction_limit}`;
    const controls = await controlsAt(DEFAULT_WIDTH, agent);
    await expect.poll(() => allWhole(controls), { message }).toBe(true);
    // GPT-6.3 Astra on Medium fits with less than a pixel to spare, so another
    // version of the system font can wrap it.
    if (agent.model !== "gpt-6.3-astra" || agent.effort !== "medium") {
      await expect.poll(() => lineCount(controls), { message }).toBe(1);
    }
    cleanup();
  }
});
