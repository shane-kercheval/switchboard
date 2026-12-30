import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { describe, expect, it } from "vitest";

import {
  contextOccupancy,
  contextReading,
  type CompactedReading,
  type OccupancyTurn,
} from "./contextOccupancy";
import type { AgentRecord } from "./types";

type Case = {
  name: string;
  agent: Pick<AgentRecord, "harness" | "model" | "compaction_limit">;
  turns: OccupancyTurn[];
  compaction: CompactedReading | null;
  size: number | null;
  expected: {
    used_tokens: number;
    window_tokens: number;
    window_fraction: number;
    compaction_limit_tokens: number;
    compaction_limit_fraction: number;
  } | null;
};

/// The cases agent access's copy of this rule runs too (`ops/context.rs`), so
/// the two cannot drift apart without one suite failing.
const fixture = JSON.parse(
  readFileSync(resolve(__dirname, "../../tests/fixtures/context-occupancy.json"), "utf8"),
) as { cases: Case[] };

describe("contextOccupancy, over the shared cases", () => {
  it("holds cases", () => {
    expect(fixture.cases.length).toBeGreaterThanOrEqual(26);
  });
  for (const c of fixture.cases) {
    it(c.name, () => {
      const reading = contextReading(c.turns, c.compaction ?? undefined);
      expect(reading?.usedTokens ?? null).toBe(c.size);
      const got = contextOccupancy(reading, c.agent);
      expect(
        got === undefined
          ? null
          : {
              used_tokens: got.usedTokens,
              window_tokens: got.windowTokens,
              window_fraction: got.windowFraction,
              compaction_limit_tokens: got.compactionLimitTokens,
              compaction_limit_fraction: got.compactionLimitFraction,
            },
      ).toEqual(c.expected);
    });
  }
});
