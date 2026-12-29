import { beforeEach, expect, test, vi } from "vitest";
import { page } from "vitest/browser";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => null),
  convertFileSrc: (p: string) => `asset://localhost/${p}`,
}));
vi.mock("$lib/native", () => ({ copyText: vi.fn(async () => undefined) }));

import { mountPanes } from "./mount";
import { registerAgent, seedTurns, resetState, userScrollTo } from "./harness";
import {
  MIN_PANE_WIDTH_PX,
  createEmptyPane,
  moveAgentToNewPane,
  restoreMaximizedPane,
  restorePane,
  _testing as panesState,
} from "$lib/state/transcriptPanes.svelte";
import {
  selectionFor,
  setRecipients,
  _testing as selectionState,
} from "$lib/state/recipientSelection.svelte";
import { setProjectCompact } from "$lib/state/transcriptPreview.svelte";
import { ALICE, PROJECT_ID, agentTurn, longText, textItem, userTurn } from "./fixtures";
import type { AgentRecord } from "$lib/types";

// Multi-pane layout behaviors that only exist with real geometry: gutter-drag
// resizing, the min-width clamp, per-pane scroll independence (two
// UnifiedTranscript anchors in one row), and Cmd+click targeting in real
// WebKit (no native side effect may swallow or reinterpret the modifier).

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
const LONG_AGENT_NAME = "reviewer-with-an-unnecessarily-long-distinguishing-suffix";
const LONG_BOB: AgentRecord = { ...BOB, name: LONG_AGENT_NAME };
const ROSTER_IDS = [ALICE.id, BOB.id];

function paneEl(i: number): HTMLElement {
  return page.getByTestId("transcript-pane").nth(i).element() as HTMLElement;
}
function paneWidth(i: number): number {
  return paneEl(i).getBoundingClientRect().width;
}
function gutterEl(): HTMLElement {
  return page.getByTestId("pane-gutter-1").element() as HTMLElement;
}

function dragGutterTo(clientX: number): void {
  const gutter = gutterEl();
  const rect = gutter.getBoundingClientRect();
  gutter.dispatchEvent(
    new PointerEvent("pointerdown", { clientX: rect.left, clientY: 300, bubbles: true }),
  );
  window.dispatchEvent(new PointerEvent("pointermove", { clientX, clientY: 300 }));
  window.dispatchEvent(new PointerEvent("pointerup", { clientX, clientY: 300 }));
}

async function seedTwoAgents(): Promise<void> {
  await registerAgent(ALICE);
  await registerAgent(BOB);
  seedTurns(ALICE.id, [
    userTurn({ id: "user-1", agentId: ALICE.id, text: longText(20) }),
    agentTurn({ id: "agent-1", agentId: ALICE.id, items: [textItem(longText(20))] }),
  ]);
  seedTurns(BOB.id, [
    userTurn({ id: "user-2", agentId: BOB.id, text: longText(20) }),
    agentTurn({ id: "agent-2", agentId: BOB.id, items: [textItem(longText(20))] }),
  ]);
}

beforeEach(() => {
  resetState();
  panesState.reset();
  selectionState.reset();
  setProjectCompact(PROJECT_ID, false);
});

test("dragging the gutter resizes both panes; total width is conserved", async () => {
  await seedTwoAgents();
  moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
  mountPanes({ projectId: PROJECT_ID, agents: [ALICE, BOB], width: 1000 });

  // Equal split to start (within a few px for the gutter itself).
  await expect.poll(() => Math.abs(paneWidth(0) - paneWidth(1))).toBeLessThan(12);
  const before0 = paneWidth(0);

  const rowLeft = paneEl(0).getBoundingClientRect().left;
  dragGutterTo(rowLeft + 620);

  await expect.poll(() => paneWidth(0)).toBeGreaterThan(before0 + 80);
  await expect
    .poll(() => Math.abs(paneWidth(0) + paneWidth(1) - (1000 - gutterEl().offsetWidth)))
    .toBeLessThan(8);
});

test("the min-width clamp holds: a gutter dragged past the floor stops there", async () => {
  await seedTwoAgents();
  moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
  mountPanes({ projectId: PROJECT_ID, agents: [ALICE, BOB], width: 1000 });
  await expect.poll(() => paneWidth(0)).toBeGreaterThan(100);

  const rowLeft = paneEl(0).getBoundingClientRect().left;
  dragGutterTo(rowLeft + 50); // far past the 360px floor

  await expect.poll(() => paneWidth(0)).toBeGreaterThanOrEqual(MIN_PANE_WIDTH_PX - 2);
});

test("pane member chips use available width and reveal their remove control on demand", async () => {
  await registerAgent(ALICE);
  await registerAgent(LONG_BOB);
  moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, LONG_BOB.id);
  mountPanes({ projectId: PROJECT_ID, agents: [ALICE, LONG_BOB], width: 1400 });

  const chip = page.getByTestId("pane-member-chip").nth(1);
  const name = page.getByTestId("pane-member-name").nth(1);
  const remove = page.getByTestId("pane-member-remove").nth(1);
  await expect.element(name).toHaveAttribute("data-truncated", "false");
  await expect.poll(() => remove.element().getBoundingClientRect().width).toBeLessThanOrEqual(2);

  await chip.hover();
  await expect.element(remove).toBeVisible();
  await expect.element(name).toHaveAttribute("data-truncated", "false");
});

test("a truncated pane member name exposes its full value in a tooltip", async () => {
  await registerAgent(ALICE);
  await registerAgent(LONG_BOB);
  moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, LONG_BOB.id);
  mountPanes({ projectId: PROJECT_ID, agents: [ALICE, LONG_BOB], width: 760 });

  const name = page.getByTestId("pane-member-name").nth(1);
  await expect.element(name).toHaveAttribute("data-truncated", "true");
  await name.hover();
  await expect.element(page.getByTestId("tooltip-content")).toHaveTextContent(LONG_AGENT_NAME);
});

test("two panes scroll independently: one held off-bottom, the other stays pinned", async () => {
  await seedTwoAgents();
  moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
  mountPanes({ projectId: PROJECT_ID, agents: [ALICE, BOB], width: 1000 });

  const transcriptOf = (i: number): HTMLElement =>
    paneEl(i).querySelector('[data-testid="unified-transcript"]') as HTMLElement;
  const distanceFromBottom = (c: HTMLElement): number =>
    c.scrollHeight - c.scrollTop - c.clientHeight;

  await expect
    .poll(() => transcriptOf(0).scrollHeight > transcriptOf(0).clientHeight + 50)
    .toBe(true);
  await expect.poll(() => distanceFromBottom(transcriptOf(0))).toBeLessThan(32);
  await expect.poll(() => distanceFromBottom(transcriptOf(1))).toBeLessThan(32);

  // Scroll pane A to the top: unpins A only.
  userScrollTo(transcriptOf(0), 0);
  await expect.poll(() => distanceFromBottom(transcriptOf(0))).toBeGreaterThan(100);

  // New content lands in BOTH panes: A holds its place, B stays pinned.
  seedTurns(ALICE.id, [
    userTurn({ id: "user-1", agentId: ALICE.id, text: longText(20) }),
    agentTurn({ id: "agent-1", agentId: ALICE.id, items: [textItem(longText(20))] }),
    agentTurn({
      id: "agent-3",
      agentId: ALICE.id,
      at: "2026-05-16T00:00:09Z",
      items: [textItem(longText(20))],
    }),
  ]);
  seedTurns(BOB.id, [
    userTurn({ id: "user-2", agentId: BOB.id, text: longText(20) }),
    agentTurn({ id: "agent-2", agentId: BOB.id, items: [textItem(longText(20))] }),
    agentTurn({
      id: "agent-4",
      agentId: BOB.id,
      at: "2026-05-16T00:00:09Z",
      items: [textItem(longText(20))],
    }),
  ]);

  await expect.poll(() => distanceFromBottom(transcriptOf(0))).toBeGreaterThan(100);
  await expect.poll(() => distanceFromBottom(transcriptOf(1))).toBeLessThan(32);
});

test("Cmd+click targets the pane in real WebKit; plain click never re-targets", async () => {
  await seedTwoAgents();
  moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
  setRecipients(PROJECT_ID, [BOB.id]);
  mountPanes({ projectId: PROJECT_ID, agents: [ALICE, BOB], width: 1000 });

  // A real modifier-click on the pane body (not the header).
  await page
    .getByTestId("transcript-pane")
    .nth(0)
    .click({ modifiers: ["Meta"] });
  await expect.poll(() => selectionFor(PROJECT_ID)).toEqual([ALICE.id]);

  setRecipients(PROJECT_ID, [BOB.id]);
  await page
    .getByTestId("transcript-pane")
    .nth(0)
    .click({ modifiers: ["Meta", "Alt"] });
  await expect.poll(() => selectionFor(PROJECT_ID)).toEqual([BOB.id]);

  setRecipients(PROJECT_ID, [ALICE.id]);
  // The coverage indicator is a real painted overlay spanning the pane — not
  // a ring on the pane element, which its opaque children would occlude.
  await expect
    .poll(() => {
      const overlay = paneEl(0).querySelector('[data-testid="pane-coverage"]');
      if (overlay === null) return 0;
      return overlay.getBoundingClientRect().width;
    })
    .toBeGreaterThan(MIN_PANE_WIDTH_PX - 2);

  // Plain click elsewhere in pane B: reading never re-aims the draft.
  await page.getByTestId("transcript-pane").nth(1).click();
  await expect.poll(() => selectionFor(PROJECT_ID)).toEqual([ALICE.id]);
});

test("holding Cmd over a stationary pane does not show the target overlay until pointer moves", async () => {
  await seedTwoAgents();
  moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
  mountPanes({ projectId: PROJECT_ID, agents: [ALICE, BOB], width: 1000 });

  await page.getByTestId("transcript-pane").nth(0).hover();
  await expect.poll(() => page.getByTestId("pane-target-overlay").elements().length).toBe(0);

  window.dispatchEvent(new KeyboardEvent("keydown", { key: "Meta", metaKey: true }));
  await expect.poll(() => page.getByTestId("pane-target-overlay").elements().length).toBe(0);

  window.dispatchEvent(
    new PointerEvent("pointermove", { clientX: 200, clientY: 250, metaKey: true }),
  );
  await expect.poll(() => page.getByTestId("pane-target-overlay").elements().length).toBe(1);

  window.dispatchEvent(new KeyboardEvent("keydown", { key: "c", metaKey: true }));
  await expect.poll(() => page.getByTestId("pane-target-overlay").elements().length).toBe(0);

  window.dispatchEvent(
    new PointerEvent("pointermove", { clientX: 210, clientY: 250, metaKey: true }),
  );
  await expect.poll(() => page.getByTestId("pane-target-overlay").elements().length).toBe(0);

  window.dispatchEvent(new KeyboardEvent("keyup", { key: "c", metaKey: true }));
  await expect.poll(() => page.getByTestId("pane-target-overlay").elements().length).toBe(0);

  window.dispatchEvent(
    new PointerEvent("pointermove", { clientX: 220, clientY: 250, metaKey: true }),
  );
  await expect.poll(() => page.getByTestId("pane-target-overlay").elements().length).toBe(1);

  window.dispatchEvent(new KeyboardEvent("keyup", { key: "Meta" }));
  await expect.poll(() => page.getByTestId("pane-target-overlay").elements().length).toBe(0);
});

test("a lost Cmd keyup is recovered by the next pointer move", async () => {
  // The armed state's only exits were keyup and blur; miss both and the overlay
  // stuck permanently, offering Cmd-click targeting with no key held. A pointer
  // event carries the true modifier state, so movement without Cmd clears it.
  await seedTwoAgents();
  moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
  mountPanes({ projectId: PROJECT_ID, agents: [ALICE, BOB], width: 1000 });

  await page.getByTestId("transcript-pane").nth(0).hover();
  window.dispatchEvent(new KeyboardEvent("keydown", { key: "Meta", metaKey: true }));
  window.dispatchEvent(
    new PointerEvent("pointermove", { clientX: 200, clientY: 250, metaKey: true }),
  );
  await expect.poll(() => page.getByTestId("pane-target-overlay").elements().length).toBe(1);

  // No keyup, no blur — just the pointer moving with Cmd genuinely up.
  window.dispatchEvent(new PointerEvent("pointermove", { clientX: 210, clientY: 250 }));
  await expect.poll(() => page.getByTestId("pane-target-overlay").elements().length).toBe(0);
});

test("minimizing a pane redistributes the row across visible panes", async () => {
  await seedTwoAgents();
  const pane2 = moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
  createEmptyPane(PROJECT_ID, ROSTER_IDS);
  mountPanes({ projectId: PROJECT_ID, agents: [ALICE, BOB], width: 1000 });

  await expect.poll(() => page.getByTestId("transcript-pane").elements().length).toBe(3);
  await page.getByTestId("pane-minimize").nth(1).click();

  await expect.poll(() => page.getByTestId("transcript-pane").elements().length).toBe(2);
  await expect.poll(() => paneWidth(0)).toBeGreaterThan(480);

  restorePane(PROJECT_ID, ROSTER_IDS, pane2);
  await expect.poll(() => page.getByTestId("transcript-pane").elements().length).toBe(3);
});

test("maximizing a pane fills the row and restore returns the split layout", async () => {
  await seedTwoAgents();
  moveAgentToNewPane(PROJECT_ID, ROSTER_IDS, BOB.id);
  mountPanes({ projectId: PROJECT_ID, agents: [ALICE, BOB], width: 1000 });

  await page.getByTestId("pane-maximize").nth(1).click();
  await expect.poll(() => page.getByTestId("transcript-pane").elements().length).toBe(1);
  await expect.poll(() => paneWidth(0)).toBeGreaterThan(980);

  restoreMaximizedPane(PROJECT_ID, ROSTER_IDS);
  await expect.poll(() => page.getByTestId("transcript-pane").elements().length).toBe(2);
  await expect.poll(() => paneWidth(0)).toBeLessThan(600);
});
