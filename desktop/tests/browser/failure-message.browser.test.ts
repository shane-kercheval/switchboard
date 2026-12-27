import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { page } from "vitest/browser";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => null),
  convertFileSrc: (p: string) => `asset://localhost/${p}`,
}));
vi.mock("$lib/native", () => ({ copyText: vi.fn(async () => undefined) }));

import { render } from "vitest-browser-svelte";
import AgentMessageBody from "$lib/components/AgentMessageBody.svelte";
import CompactionTurn from "$lib/components/CompactionTurn.svelte";
import ContextBreakdown from "$lib/components/ContextBreakdown.svelte";
import WorkflowRunPanel from "$lib/components/WorkflowRunPanel.svelte";
import WorkflowSteps from "$lib/components/WorkflowSteps.svelte";
import type { ConversationItem, WorkflowStepInfo } from "$lib/types";
import SidebarHost from "./SidebarHost.svelte";
import TranscriptHost from "./TranscriptHost.svelte";
import { registerAgent, resetState, seedTurns, state } from "./harness";
import { agentTurn, ALICE, BOB, PROJECT_ID, textItem, userTurn } from "./fixtures";

// A harness's own failure text can hold several errors, one per line, and an
// unbroken path wider than the column. Every view that shows it has to keep the
// lines apart and the path inside.
const REASON = `The first error.\n/Users/person/${"a".repeat(200)}/file.txt`;
const LINES_KEPT = /The first error\.\n\/Users\/person\//;
const WIDTH = 320;

const hosts: HTMLElement[] = [];

beforeEach(() => {
  resetState();
});

afterEach(() => {
  for (const host of hosts.splice(0)) host.remove();
});

function narrowHost(): HTMLElement {
  const host = document.createElement("div");
  host.style.width = `${WIDTH}px`;
  document.body.appendChild(host);
  hosts.push(host);
  return host;
}

function find(testid: string): HTMLElement | null {
  return document.querySelector<HTMLElement>(`[data-testid="${testid}"]`);
}

/** The right edge of the drawn text, which an element's own box can hide: a
 * block keeps its width while its text runs past it. */
function textRight(el: HTMLElement): number {
  const range = document.createRange();
  range.selectNodeContents(el);
  return Math.max(...[...range.getClientRects()].map((rect) => rect.right));
}

async function expectReadable(
  text: () => HTMLElement | null,
  column: () => HTMLElement,
): Promise<void> {
  await expect.poll(() => text()?.innerText ?? "").toMatch(LINES_KEPT);
  expect(textRight(text()!)).toBeLessThanOrEqual(column().getBoundingClientRect().right + 1);
}

/** What the journal gives back for a send whose only recipient failed: the
 * user's message, and the outcome that answers it. */
function savedFailedSend(agentId: string, sendId: string): ConversationItem[] {
  return [
    {
      kind: "user_message",
      id: sendId,
      send_id: sendId,
      agent_ids: [agentId],
      text: "Review this.",
      attachments: [],
      at: "2026-05-16T00:00:00Z",
    },
    savedFailure(agentId, sendId),
  ];
}

function savedFailure(agentId: string, sendId: string): ConversationItem {
  return {
    kind: "outcome",
    turn_id: `outcome-${agentId}`,
    send_id: sendId,
    agent_id: agentId,
    status: "failed",
    reason: REASON,
    failure_kind: "harness_error",
    at: "2026-05-16T00:00:05Z",
  };
}

const FAILED_STEP: WorkflowStepInfo = {
  kind: "send",
  label: "Send the review",
  description: null,
  prompt: null,
  recipients: [],
  feeds_from: [],
};

const FAILED_RUN = {
  run_id: "run-1",
  workflow: "review",
  step: 0,
  total: 1,
  status: "failed" as const,
  reason: REASON,
  steps: [],
};

describe("a long failure reason keeps its lines and stays in its column", () => {
  test("in a live reply", async () => {
    const host = narrowHost();
    const turn = {
      ...agentTurn({ id: "turn-failed", agentId: ALICE.id, items: [], status: "failed" }),
      error: REASON,
    };
    render(AgentMessageBody, { props: { turn, settled: true }, target: host });

    await expectReadable(
      () => find("turn-error"),
      () => host,
    );
  });

  test("in a failed compaction", async () => {
    const host = narrowHost();
    render(CompactionTurn, { props: { status: "failed", error: REASON }, target: host });

    await expectReadable(
      () => find("compaction-turn-label"),
      () => host,
    );
  });

  test("in a reopened reply", async () => {
    await registerAgent(ALICE);
    render(TranscriptHost, {
      projectId: PROJECT_ID,
      agents: [ALICE],
      width: WIDTH,
      overlay: savedFailedSend(ALICE.id, "send-1"),
    });

    const row = (): HTMLElement => find("turn-outcome")!;
    await expect.poll(() => find("turn-outcome")).not.toBeNull();
    expect(document.querySelector<HTMLElement>('[data-role="user"]')?.innerText).toContain(
      "Review this.",
    );
    await expectReadable(row, row);
  });

  test("in a reopened reply beside another agent's", async () => {
    const sendId = "send-1";
    for (const agent of [ALICE, BOB]) {
      await registerAgent(agent);
      seedTurns(agent.id, [
        userTurn({ id: `user-${agent.id}`, agentId: agent.id, text: "Review this.", sendId }),
        agentTurn({
          id: `reply-${agent.id}`,
          agentId: agent.id,
          sendId,
          status: agent === ALICE ? "failed" : "complete",
          items: [textItem("A reply.")],
        }),
      ]);
    }
    render(TranscriptHost, {
      projectId: PROJECT_ID,
      agents: [ALICE, BOB],
      width: 640,
      overlay: [savedFailure(ALICE.id, sendId)],
    });

    const column = (): HTMLElement => find("fanout-column")!;
    await expect.poll(() => find("outcome-failed")).not.toBeNull();
    expect(document.querySelectorAll('[data-testid="fanout-column"]')).toHaveLength(2);
    await expectReadable(column, column);
  });

  test("in the context breakdown", async () => {
    render(ContextBreakdown, {
      open: true,
      onClose: () => undefined,
      agentName: "alice",
      report: undefined,
      request: { send_id: "s", phase: "failed", error: REASON },
    });

    const note = (): HTMLElement | null => find("context-breakdown-request-note");
    await expectReadable(note, () => note()!);
  });

  test("in the agent card's tooltip", async () => {
    await registerAgent(ALICE);
    state.runtimes[ALICE.id] = {
      ...state.runtimes[ALICE.id]!,
      last_error: { message: REASON, kind: "harness_error" },
    };
    render(SidebarHost, { projectId: PROJECT_ID, agents: [ALICE] });
    await page.getByTestId("agent-status").hover();

    const reason = (): HTMLElement | null => find("agent-status-failure-reason");
    await expectReadable(reason, () => reason()!);
  });

  test("in a failed workflow step", async () => {
    const host = narrowHost();
    render(WorkflowSteps, {
      props: {
        steps: [FAILED_STEP],
        mode: "live",
        current: 0,
        status: "failed",
        reason: REASON,
      },
      target: host,
    });

    await expectReadable(
      () => find("workflow-step-reason-0"),
      () => host,
    );
  });

  test("in a failed workflow run with no step list", async () => {
    const host = narrowHost();
    render(WorkflowRunPanel, {
      props: { projectId: PROJECT_ID, run: FAILED_RUN },
      target: host,
    });

    await expectReadable(
      () => find("workflow-run-reason"),
      () => host,
    );
  });
});

describe("a failed compaction's row", () => {
  test("shows the token counts whole, below the reason", async () => {
    const host = narrowHost();
    render(CompactionTurn, {
      props: { status: "failed", error: REASON, before: 120_000, after: 18_000 },
      target: host,
    });

    await expect.poll(() => find("compaction-turn-counts")?.innerText).toBe("120k → 18k tokens");
    const counts = find("compaction-turn-counts")!;
    expect(textRight(counts)).toBeLessThanOrEqual(host.getBoundingClientRect().right);
    expect(counts.getBoundingClientRect().top).toBeGreaterThanOrEqual(
      find("compaction-turn-label")!.getBoundingClientRect().bottom,
    );
  });

  test("lines its icon up with the first line of the reason", async () => {
    render(CompactionTurn, { props: { status: "failed", error: REASON }, target: narrowHost() });

    await expect.poll(() => find("compaction-turn-label")).not.toBeNull();
    const range = document.createRange();
    range.selectNodeContents(find("compaction-turn-label")!);
    const middle = (rect: DOMRect): number => rect.top + rect.height / 2;
    const icon = find("compaction-turn")!.querySelector("svg")!.getBoundingClientRect();
    expect(Math.abs(middle(icon) - middle(range.getClientRects()[0]!))).toBeLessThanOrEqual(0.75);
  });

  test("sits where a completed row does when the reason fits on one line", async () => {
    const offset = async (status: "complete" | "failed"): Promise<number[]> => {
      const host = narrowHost();
      render(CompactionTurn, { props: { status, error: "Stopped." }, target: host });
      const label = (): HTMLElement | null => host.querySelector('[data-testid$="turn-label"]');
      await expect.poll(label).not.toBeNull();
      const row = host.firstElementChild!.getBoundingClientRect();
      return [row.height, label()!.getBoundingClientRect().top - row.top];
    };

    expect(await offset("failed")).toEqual(await offset("complete"));
  });
});
