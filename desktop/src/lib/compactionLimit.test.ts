import { describe, expect, it } from "vitest";

import fixture from "../../tests/fixtures/compaction-limit.json";
import { DEFAULT_AGENT_SELECTIONS } from "./agentSelection";
import {
  autoCompactionLimitTokens,
  compactionLimitTokens,
  effectiveCompactionLimit,
  fittingCompactionLimits,
} from "./compactionLimit";
import { ALL_HARNESSES, SUPPORTS_COMPACTION_LIMIT } from "./harnessDisplay";
import type { HarnessKind } from "./types";

describe("compaction limits, over the shared cases", () => {
  for (const c of fixture.cases) {
    it(c.name, () => {
      const harness = c.harness as HarnessKind;
      const effective = effectiveCompactionLimit(harness, c.model, c.saved);
      expect({
        sizes: fittingCompactionLimits(harness, c.model).map(({ value }) => value),
        effective,
        tokens: effective === null ? null : compactionLimitTokens(harness, c.model, effective),
        auto_tokens: autoCompactionLimitTokens(harness, c.model),
      }).toEqual({
        sizes: c.sizes,
        effective: c.effective,
        tokens: c.tokens,
        auto_tokens: c.auto_tokens,
      });
      expect(compactionLimitTokens(harness, c.model, "700k")).toBeNull();
    });
  }
});

it("a harness has a built-in limit, in effect on its default model, exactly when it has the setting", () => {
  for (const harness of ALL_HARNESSES) {
    const { default_model, default_compaction_limit } = DEFAULT_AGENT_SELECTIONS[harness];
    expect(default_compaction_limit !== null, harness).toBe(SUPPORTS_COMPACTION_LIMIT[harness]);
    expect(effectiveCompactionLimit(harness, default_model, default_compaction_limit)).toBe(
      default_compaction_limit,
    );
  }
});
