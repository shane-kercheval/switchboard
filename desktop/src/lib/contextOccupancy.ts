/// Context occupancy: how full an agent's context is after its newest finished
/// turn, or the size a compaction newer than that turn left behind. A
/// forward-looking signal ("how full will the next turn's context be"). The
/// raw operands come back beside the fractions because the meter shows both,
/// and rescanning the transcript for them could disagree with the fraction on
/// a mid-render update.
///
/// Two steps: `contextReading` finds what was last reported, whose count is the
/// conversation's current size with or without a window, and `contextOccupancy`
/// measures it against the agent's compaction limit. The limit depends on the
/// agent's record, so a change of model or limit moves the figures with no new
/// turn.
///
/// **One rule, in two places.** Agent access reports the same figure to an
/// orchestrator (`desktop/src-tauri/src/ops/context.rs`), so the rule lives
/// here as a pure function and both copies run the cases in
/// `desktop/tests/fixtures/context-occupancy.json`. A change to the rule is
/// made in both and added to that file.
///
/// `context_tokens_after_turn` is the harness-reconciled occupancy (see
/// `TurnUsage`): for Claude it sums the disjoint cache fields (cached +
/// cache-creation, which `input_tokens` alone excludes), for Codex the adapter
/// substitutes the session file's per-turn `last_token_usage` because the
/// stream reports thread-cumulative totals. Consuming the pre-reconciled value
/// keeps this formula harness-agnostic — do not re-add per-harness token
/// summation here. Both it and `context_window` must be present; otherwise the
/// bar is hidden. An impossible occupancy is hidden rather than clamped, so bad
/// telemetry never masquerades as a plausible 100%.
///
/// A compaction marker newer than that turn supersedes it. Live, a completed
/// compaction is itself a turn with usage, so this matters after a reopen,
/// when the marker is the compaction's only trace and the newest turn is the
/// reply before it: without the marker the bar would show the pre-compaction
/// size until the agent's next reply. A marker's own window is the one the
/// compaction ran with: Codex records it in the session file, and for Claude
/// the loader reattaches the window saved at compaction time. A marker with
/// none (a Claude compaction run outside Switchboard, or before that window
/// was saved) borrows the superseded turn's, which is wrong only if the
/// model's window changed between that reply and the compaction, and only
/// until the next reply.
import {
  autoCompactionLimitTokens,
  compactionLimitTokens,
  effectiveCompactionLimit,
} from "$lib/compactionLimit";
import type { AgentRecord, TurnUsage } from "$lib/types";
import { isIsoTimestampAfter } from "$lib/utils";

/// What an agent's newest usage-bearing turn or compaction reported.
export type ContextReading = {
  /// The conversation's current size. Known without a window for a reopened
  /// Claude conversation whose saved window is of another turn.
  usedTokens: number | null;
  windowTokens: number | null;
};

export type ContextOccupancy = {
  usedTokens: number;
  windowTokens: number;
  windowFraction: number;
  compactionLimitTokens: number;
  /// Above 1 when the conversation is larger than the limit, as it can be after
  /// a switch to a model with a smaller one.
  compactionLimitFraction: number;
  /// The window stands in for a Claude agent's limit, so what the figures
  /// divide by is not a compaction limit.
  limitIsWindow: boolean;
};

/// An agent's newest compaction marker that recorded the compacted context's
/// size: when it happened, the size, and the window it ran with when known.
export type CompactedReading = { at: string; tokens: number; window: number | null };

/// The parts of a turn the rule reads.
export type OccupancyTurn = {
  role: string;
  status?: string;
  started_at: string;
  ended_at?: string | null;
  usage?: TurnUsage | null;
};

export function contextReading(
  turns: readonly OccupancyTurn[],
  compacted: CompactedReading | undefined,
): ContextReading | undefined {
  let latest: { at: string; usage: TurnUsage } | undefined;
  for (let i = turns.length - 1; i >= 0; i--) {
    const turn = turns[i];
    // A streaming turn has no terminal usage yet, so keep showing the last
    // completed state while it runs. Once a terminal usage record exists it
    // is authoritative: missing/invalid operands clean-hide rather than
    // falling back to an older, stale percentage.
    if (
      turn?.role !== "agent" ||
      turn.status === "streaming" ||
      turn.usage === undefined ||
      turn.usage === null
    )
      continue;
    latest = { at: turn.ended_at ?? turn.started_at, usage: turn.usage };
    break;
  }
  if (
    compacted !== undefined &&
    (latest === undefined || isIsoTimestampAfter(compacted.at, latest.at))
  ) {
    return {
      usedTokens: compacted.tokens,
      windowTokens: compacted.window ?? latest?.usage.context_window ?? null,
    };
  }
  if (latest === undefined) return undefined;
  return {
    usedTokens: latest.usage.context_tokens_after_turn ?? null,
    windowTokens: latest.usage.context_window ?? null,
  };
}

/// The figures for `agent` as its model and limit are now, not as they were for
/// the turn.
export function contextOccupancy(
  reading: ContextReading | undefined,
  agent: Pick<AgentRecord, "harness" | "model" | "compaction_limit">,
): ContextOccupancy | undefined {
  const used = reading?.usedTokens ?? null;
  const window = reading?.windowTokens ?? null;
  if (used === null || window === null || window === 0 || used > window) return undefined;
  const isClaude = agent.harness === "claude_code";
  // Codex's limit is the window it ran the turn with.
  const limit = isClaude ? claudeLimitTokens(agent.model, agent.compaction_limit, window) : null;
  const compactionLimit = limit ?? window;
  return {
    usedTokens: used,
    windowTokens: window,
    windowFraction: used / window,
    compactionLimitTokens: compactionLimit,
    compactionLimitFraction: used / compactionLimit,
    limitIsWindow: isClaude && limit === null,
  };
}

/// A Claude agent's limit in tokens, or `null` when the reported window stands
/// in for it: on a model that is not listed, `auto` has no known number and a
/// size can be larger than the window. A listed model takes its limit from the
/// tables, because the window is that of the model the last turn ran on.
function claudeLimitTokens(
  model: string | null,
  saved: string | null,
  window: number,
): number | null {
  const effective = effectiveCompactionLimit("claude_code", model, saved);
  if (effective === null) return null;
  const limit = compactionLimitTokens("claude_code", model, effective);
  const listed = autoCompactionLimitTokens("claude_code", model) !== null;
  return limit !== null && (listed || limit <= window) ? limit : null;
}
