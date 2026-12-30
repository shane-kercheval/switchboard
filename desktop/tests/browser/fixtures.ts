import type { AgentRecord, ToolFacet } from "$lib/types";
import type { Turn } from "$lib/state/index.svelte";

// Shared seed data for the transcript browser specs. Mirrors the agent/turn shapes the
// jsdom suite (`UnifiedTranscript.test.ts`) uses, so the two suites stay legible
// against each other. Builders keep specs focused on the layout fact under test.
// Shape twin of `$lib/dev/largeTranscript.ts` (which builds `Turn`s directly so
// src never imports tests) — semantic conventions (send_id grouping, timestamp
// ordering) must change in both; the type system only catches shape drift.

export const PROJECT_ID = "00000000-0000-7000-8000-0000000000ff";

export const ALICE: AgentRecord = {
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

/** Second agent for fan-out specs (same project as ALICE). */
export const BOB: AgentRecord = {
  ...ALICE,
  id: "00000000-0000-7000-8000-000000000bbb",
  name: "bob",
  session_locator: { uuid: "00000000-0000-7000-8000-000000000002" },
};

type AgentTurn = Extract<Turn, { role: "agent" }>;
type Item = AgentTurn["items"][number];

/** A block of text tall enough to overflow the 14rem clip at any sane font size. */
export function longText(lines = 40, prefix = "Line"): string {
  return Array.from({ length: lines }, (_, i) => `${prefix} ${i + 1} of a long message.`).join(
    "\n",
  );
}

export function textItem(text: string): Item {
  return { item_kind: "text", kind: "text", text };
}

export function toolItem(opts: {
  id: string;
  name?: string;
  command?: string;
  facet?: ToolFacet;
}): Item {
  return {
    item_kind: "tool",
    facet: opts.facet ?? { facet_kind: "other" },
    tool_use_id: opts.id,
    kind: "builtin",
    name: opts.name ?? "Bash",
    input: { command: opts.command ?? "echo hi" },
    output: "ok\n",
    is_error: false,
    started_at: "2026-05-16T00:00:01Z",
    completed_at: "2026-05-16T00:00:02Z",
  };
}

export function userTurn(opts: {
  id: string;
  agentId: string;
  text: string;
  at?: string;
  sendId?: string;
  /** Queued: accepted but not started on this agent. */
  pending?: true;
}): Turn {
  return {
    role: "user",
    turn_id: opts.id,
    agent_id: opts.agentId,
    started_at: opts.at ?? "2026-05-16T00:00:00Z",
    text: opts.text,
    ...(opts.sendId ? { send_id: opts.sendId } : {}),
    ...(opts.pending ? { pending: opts.pending } : {}),
  };
}

/** `count` short exchanges (prompt + one-line answer) for `agentId`, stamped after
 * every other fixture timestamp. Nothing in them clips or toggles, so specs append
 * them to push the message under test out of the recent-sends range (which opens
 * expanded) without adding competing toggles. */
export function paddingSends(agentId: string, count: number): Turn[] {
  return Array.from({ length: count }, (_, i): Turn[] => {
    const at = `2026-05-16T01:00:${String(i).padStart(2, "0")}Z`;
    return [
      userTurn({
        id: `pad-user-${i}-${agentId}`,
        agentId,
        text: "padding",
        at,
        sendId: `pad-send-${i}-${agentId}`,
      }),
      agentTurn({
        id: `pad-agent-${i}-${agentId}`,
        agentId,
        at,
        endedAt: at,
        sendId: `pad-send-${i}-${agentId}`,
        items: [textItem("padding reply")],
      }),
    ];
  }).flat();
}

export function agentTurn(opts: {
  id: string;
  agentId: string;
  items: Item[];
  status?: AgentTurn["status"];
  at?: string;
  endedAt?: string;
  sendId?: string;
  model?: string;
  /** The harness's durable message id — what makes a reply pinnable. */
  hydrationKey?: string;
}): AgentTurn {
  return {
    role: "agent",
    turn_id: opts.id,
    agent_id: opts.agentId,
    started_at: opts.at ?? "2026-05-16T00:00:01Z",
    status: opts.status ?? "complete",
    items: opts.items,
    ...(opts.endedAt ? { ended_at: opts.endedAt } : {}),
    ...(opts.sendId ? { send_id: opts.sendId } : {}),
    ...(opts.model ? { model: opts.model } : {}),
    ...(opts.hydrationKey ? { hydration_key: opts.hydrationKey } : {}),
  };
}
