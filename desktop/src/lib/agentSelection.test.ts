import { describe, expect, it, vi } from "vitest";
import {
  ALL_HARNESSES,
  SUPPORTS_EFFORT_SELECTION,
  SUPPORTS_MODEL_SELECTION,
} from "./harnessDisplay";
import {
  DEFAULT_AGENT_SELECTIONS,
  EFFORT_OPTIONS,
  MODEL_OPTIONS,
  activatableEffortValues,
  claudeModelFamilyLabel,
  defaultAgentName,
  defaultAgentNameForSelection,
  effortIsRequired,
  effortOptionsFor,
  effortSupportFor,
  modelLabel,
  resolveModelChange,
  selectionChanges,
  selectionForNewAgent,
  selectionIsValid,
} from "./agentSelection";
import antigravityModels from "./antigravityModels.json";
import { canonicalizeForUniqueness, validateAgentName } from "./agentName";
import type { AgentSelection } from "./types";

// No model agy offers today lacks an effort axis, but the pickers still handle
// one (agy 1.1.19 offered two), so these tests add one to the model table.
vi.mock("./antigravityModels.json", async (importOriginal) =>
  (await import("../../tests/fixtures/antigravityModels")).withStandIns(importOriginal),
);

function selection(over: Partial<AgentSelection> = {}): AgentSelection {
  return {
    model: "opus",
    effort: "high",
    model_choices: ["opus", "sonnet"],
    effort_choices: ["high", "medium"],
    compaction_limit: "1m",
    ...over,
  };
}

describe("agent selection catalogs", () => {
  for (const harness of ALL_HARNESSES) {
    it(`${harness}: capabilities, options, and defaults agree`, () => {
      const defaults = DEFAULT_AGENT_SELECTIONS[harness];
      expect(MODEL_OPTIONS[harness].length > 0).toBe(SUPPORTS_MODEL_SELECTION[harness]);
      expect(EFFORT_OPTIONS[harness].length > 0).toBe(SUPPORTS_EFFORT_SELECTION[harness]);
      expect(defaults.model_choices).toContain(defaults.default_model);
      expect(defaults.effort_choices).toContain(defaults.default_effort);
      expect(
        effortOptionsFor(harness, defaults.default_model ?? undefined).map(({ value }) => value),
      ).toContain(defaults.default_effort);
      expect(MODEL_OPTIONS[harness].map(({ value }) => value)).toEqual(
        expect.arrayContaining(defaults.model_choices),
      );
      expect(EFFORT_OPTIONS[harness].map(({ value }) => value)).toEqual(
        expect.arrayContaining(defaults.effort_choices),
      );
    });
  }

  it("ships the top and middle models at XHigh and Medium, starting on the middle model at XHigh", () => {
    expect(DEFAULT_AGENT_SELECTIONS.claude_code).toEqual({
      model_choices: ["fable", "opus"],
      effort_choices: ["xhigh", "medium"],
      default_compaction_limit: "1m",
      default_model: "opus",
      default_effort: "xhigh",
    });
    expect(DEFAULT_AGENT_SELECTIONS.codex).toEqual({
      model_choices: ["gpt-6.3-astra", "gpt-6.2-sol"],
      effort_choices: ["xhigh", "medium"],
      default_compaction_limit: "auto",
      default_model: "gpt-6.2-sol",
      default_effort: "xhigh",
    });
    expect(DEFAULT_AGENT_SELECTIONS.antigravity).toEqual({
      model_choices: ["gemini-4-carbon", "gemini-4-neon"],
      effort_choices: ["xhigh", "medium"],
      default_compaction_limit: null,
      default_model: "gemini-4-neon",
      default_effort: "xhigh",
    });
  });

  it("starts a new Antigravity agent on XHigh and moves it to Medium when switched to Carbon", () => {
    const defaults = DEFAULT_AGENT_SELECTIONS.antigravity;
    const created = selectionForNewAgent(defaults, "antigravity");
    expect(created).toMatchObject({
      ok: true,
      selection: { model: "gemini-4-neon", effort: "xhigh" },
    });
    if (!created.ok) return;

    expect(effortOptionsFor("antigravity", "gemini-4-carbon").map(({ value }) => value)).toEqual([
      "low",
      "medium",
      "high",
    ]);
    expect(resolveModelChange(created.selection, "antigravity", "gemini-4-carbon")).toMatchObject({
      ok: true,
      selection: { model: "gemini-4-carbon", effort: "medium" },
    });
  });

  it("offers only reasoning-bearing Codex effort levels", () => {
    expect(EFFORT_OPTIONS.codex.map(({ value }) => value)).toEqual([
      "low",
      "medium",
      "high",
      "xhigh",
      "max",
      "ultra",
    ]);
  });

  it("looks up Claude extended-context effort by the base ID", () => {
    for (const id of ["claude-opus-4-6", "claude-sonnet-4-6", "opus", "sonnet"]) {
      const base = effortSupportFor("claude_code", id);
      expect(base.kind).toBe("known");
      expect(effortSupportFor("claude_code", `${id}[1m]`)).toEqual(base);
    }
    expect(effortSupportFor("claude_code", "custom-claude[1m]").kind).toBe("unknown");
    expect(effortSupportFor("codex", "gpt-6-luna[1m]").kind).toBe("unknown");
  });

  it("offers the current GPT-6 family", () => {
    expect(MODEL_OPTIONS.codex).toEqual([
      { label: "GPT-6.3 Astra", value: "gpt-6.3-astra" },
      { label: "GPT-6.2 Sol", value: "gpt-6.2-sol" },
      { label: "GPT-6.1 Terra", value: "gpt-6.1-terra" },
      { label: "GPT-6 Luna", value: "gpt-6-luna" },
    ]);
  });
});

describe("Antigravity effort support", () => {
  const values = (model: string | undefined) =>
    effortOptionsFor("antigravity", model).map(({ value }) => value);

  it("distinguishes known levels, explicit no-effort models, and unknown models", () => {
    expect(values("three-level-model")).toEqual(["low", "medium", "high"]);
    expect(values("medium-only-model")).toEqual(["medium"]);
    expect(effortSupportFor("antigravity", "no-effort-model")).toEqual({ kind: "none" });
    expect(effortSupportFor("antigravity", "future-model").kind).toBe("unknown");
  });

  it("classifies every curated Antigravity model explicitly", () => {
    for (const { value } of MODEL_OPTIONS.antigravity) {
      expect(effortSupportFor("antigravity", value).kind, value).not.toBe("unknown");
    }
  });

  it("offers every effort level the model table lists, for offered, left-out and retired models", () => {
    const models: readonly { value: string; efforts: readonly string[] | null }[] = [
      ...antigravityModels.models,
      ...antigravityModels.left_out,
      ...antigravityModels.retired,
    ];
    for (const { value, efforts } of models) {
      expect(values(value), value).toEqual(efforts ?? []);
    }
  });

  it("offers XHigh only to models that take it", () => {
    expect(EFFORT_OPTIONS.antigravity.map(({ value }) => value)).toEqual([
      "low",
      "medium",
      "high",
      "xhigh",
    ]);
    expect(values("three-level-model")).not.toContain("xhigh");
  });

  it("keeps a left-out model's levels, so an agent on it cannot pick one it lacks", () => {
    const onLeftOut = selection({
      model: "left-out-model",
      effort: "medium",
      model_choices: ["left-out-model"],
      effort_choices: ["medium", "xhigh"],
      compaction_limit: null,
    });
    expect(MODEL_OPTIONS.antigravity.map(({ value }) => value)).not.toContain("left-out-model");
    expect(effortSupportFor("antigravity", "left-out-model").kind).toBe("known");
    expect(effortIsRequired("antigravity", "left-out-model")).toBe(true);
    expect([...activatableEffortValues(onLeftOut, "antigravity")]).toEqual(["medium"]);
    expect(selectionIsValid({ ...onLeftOut, effort: "xhigh" }, "antigravity")).toBe(false);
  });

  it("keeps a retired model's levels, so an agent saved on it shows the levels it had", () => {
    const onRetired = selection({
      model: "retired-table-model",
      effort: "medium",
      model_choices: ["retired-table-model"],
      effort_choices: ["medium", "xhigh"],
      compaction_limit: null,
    });
    expect(MODEL_OPTIONS.antigravity.map(({ value }) => value)).not.toContain(
      "retired-table-model",
    );
    expect(effortSupportFor("antigravity", "retired-table-model").kind).toBe("known");
    expect([...activatableEffortValues(onRetired, "antigravity")]).toEqual(["medium"]);
  });

  it("requires effort only for known effort-bearing Antigravity models", () => {
    expect(effortIsRequired("antigravity", "medium-only-model")).toBe(true);
    expect(effortIsRequired("antigravity", "no-effort-model")).toBe(false);
    expect(effortIsRequired("antigravity", "future-model")).toBe(false);
    expect(effortIsRequired("codex", "gpt-5.6-sol")).toBe(false);
  });

  it("keeps the configured presentation set while restricting activation", () => {
    const configured = selection({
      model: "medium-only-model",
      effort: "medium",
      model_choices: ["medium-only-model"],
      effort_choices: ["medium", "high"],
      compaction_limit: null,
    });
    expect(configured.effort_choices).toEqual(["medium", "high"]);
    expect([...activatableEffortValues(configured, "antigravity")]).toEqual(["medium"]);
  });
});

describe("selectionForNewAgent", () => {
  it("preserves effort choices but clears the active effort for a no-effort model", () => {
    expect(
      selectionForNewAgent(
        {
          model_choices: ["no-effort-model", "three-level-model"],
          effort_choices: ["high", "medium"],
          default_compaction_limit: null,
          default_model: "no-effort-model",
          default_effort: "high",
        },
        "antigravity",
      ),
    ).toEqual({
      ok: true,
      selection: {
        model: "no-effort-model",
        effort: null,
        model_choices: ["no-effort-model", "three-level-model"],
        effort_choices: ["high", "medium"],
        compaction_limit: null,
      },
    });
  });

  it("starts a default the model lacks on the nearest configured effort below it", () => {
    expect(
      selectionForNewAgent(
        {
          model_choices: ["low-high-model"],
          effort_choices: ["low", "medium", "high"],
          default_compaction_limit: null,
          default_model: "low-high-model",
          default_effort: "medium",
        },
        "antigravity",
      ),
    ).toMatchObject({ ok: true, selection: { model: "low-high-model", effort: "low" } });
  });

  it("resolves an incompatible effort and reports a configuration with no valid choice", () => {
    expect(
      selectionForNewAgent(
        {
          model_choices: ["medium-only-model"],
          effort_choices: ["high", "medium"],
          default_compaction_limit: null,
          default_model: "medium-only-model",
          default_effort: "high",
        },
        "antigravity",
      ),
    ).toMatchObject({ ok: true, selection: { effort: "medium" } });

    expect(
      selectionForNewAgent(
        {
          model_choices: ["medium-only-model"],
          effort_choices: ["high"],
          default_compaction_limit: null,
          default_model: "medium-only-model",
          default_effort: "high",
        },
        "antigravity",
      ),
    ).toMatchObject({
      ok: false,
      selection: { model: "medium-only-model", effort: "high" },
    });
  });
});

describe("the compaction limit in a selection", () => {
  it("comes from the defaults, whether or not it fits the default model", () => {
    for (const default_model of ["claude-sonnet-4-6", null]) {
      const created = selectionForNewAgent(
        {
          ...DEFAULT_AGENT_SELECTIONS.claude_code,
          default_model,
          default_compaction_limit: "500k",
        },
        "claude_code",
      );
      expect(created.selection.compaction_limit).toBe("500k");
    }
  });

  it("is sent only when it changed", () => {
    const before = selection({ compaction_limit: "1m" });
    expect(selectionChanges(before, { ...before, compaction_limit: "auto" })).toEqual({
      compaction_limit: "auto",
    });
    expect(selectionChanges(before, { ...before, model: "sonnet" })).toEqual({ model: "sonnet" });
  });
});

describe("resolveModelChange", () => {
  const configured = selection({
    model: "three-level-model",
    effort: "high",
    model_choices: ["three-level-model", "medium-only-model"],
    effort_choices: ["high", "medium", "low"],
    compaction_limit: null,
  });

  it("preserves valid effort and otherwise chooses the nearest compatible configured effort below it", () => {
    expect(resolveModelChange(configured, "antigravity", "other-three-level-model")).toMatchObject({
      ok: true,
      selection: { model: "other-three-level-model", effort: "high" },
    });
    expect(resolveModelChange(configured, "antigravity", "medium-only-model")).toMatchObject({
      ok: true,
      selection: { model: "medium-only-model", effort: "medium" },
    });
    // "Nearest" is in level order, not quick-choice order: `high`, not the
    // `low` listed after `xhigh`.
    expect(
      resolveModelChange(
        {
          ...configured,
          model: "future-model",
          effort: "xhigh",
          effort_choices: ["xhigh", "low", "high", "medium"],
        },
        "antigravity",
        "three-level-model",
      ),
    ).toMatchObject({ ok: true, selection: { model: "three-level-model", effort: "high" } });
  });

  it("never picks a configured effort above the current one when a lower one fits", () => {
    // low-high-model skips `medium`, so `high` is accepted but above the agent.
    expect(
      resolveModelChange(
        { ...configured, effort: "medium", effort_choices: ["low", "medium", "high"] },
        "antigravity",
        "low-high-model",
      ),
    ).toMatchObject({ ok: true, selection: { model: "low-high-model", effort: "low" } });
  });

  it("ranks max above the levels the model takes", () => {
    expect(
      resolveModelChange(
        { ...configured, model: "future-model", effort: "max", effort_choices: ["high", "low"] },
        "antigravity",
        "three-level-model",
      ),
    ).toMatchObject({ ok: true, selection: { model: "three-level-model", effort: "high" } });
  });

  it("falls back to the lowest compatible configured effort when none is at or below the current one", () => {
    // Every quick choice medium-only-model accepts is above `low`.
    expect(
      resolveModelChange(
        { ...configured, effort: "low", effort_choices: ["low", "medium", "high"] },
        "antigravity",
        "medium-only-model",
      ),
    ).toMatchObject({ ok: true, selection: { model: "medium-only-model", effort: "medium" } });
    // No level to measure from: an unset effort, or one agy does not know.
    for (const effort of [null, "ultra"]) {
      expect(
        resolveModelChange(
          {
            ...configured,
            model: "future-model",
            effort,
            effort_choices: ["high", "low"],
          },
          "antigravity",
          "three-level-model",
        ),
        String(effort),
      ).toMatchObject({ ok: true, selection: { model: "three-level-model", effort: "low" } });
    }
  });

  it("clears effort only for an explicitly known no-effort model", () => {
    expect(resolveModelChange(configured, "antigravity", "no-effort-model")).toMatchObject({
      ok: true,
      selection: { model: "no-effort-model", effort: null },
    });
    expect(resolveModelChange(configured, "antigravity", "future-model")).toMatchObject({
      ok: true,
      selection: { model: "future-model", effort: "high" },
    });
  });

  it("refuses a known model when no configured effort can satisfy it", () => {
    expect(
      resolveModelChange(
        { ...configured, effort: "high", effort_choices: ["high"] },
        "antigravity",
        "medium-only-model",
      ),
    ).toEqual({
      ok: false,
      reason: "No configured reasoning effort is compatible with that model.",
    });
  });

  it("validates known pairs without treating unknown models as invalid", () => {
    expect(selectionIsValid(configured, "antigravity")).toBe(true);
    expect(selectionIsValid({ ...configured, model: "medium-only-model" }, "antigravity")).toBe(
      false,
    );
    expect(selectionIsValid({ ...configured, model: "future-model" }, "antigravity")).toBe(true);
  });
});

describe("default agent naming", () => {
  it("uses model and effort only when neither axis has multiple choices", () => {
    expect(
      defaultAgentNameForSelection(
        "claude_code",
        selection({ model_choices: ["opus"], effort_choices: ["high"] }),
      ),
    ).toBe("opus-high");
    expect(defaultAgentNameForSelection("claude_code", selection())).toBe("claude");
    expect(
      defaultAgentNameForSelection(
        "claude_code",
        selection({ model_choices: ["opus"], effort_choices: ["high", "medium"] }),
      ),
    ).toBe("claude");
  });

  it("slugifies vendor model ids and falls back when no model is selected", () => {
    expect(defaultAgentName("codex", "gpt-6.1-terra", "medium")).toBe("gpt-6-1-terra-medium");
    expect(defaultAgentName("antigravity", undefined, undefined)).toBe("antigravity");
  });

  for (const harness of ALL_HARNESSES) {
    it(`${harness}: every built-in name is valid`, () => {
      const defaults = DEFAULT_AGENT_SELECTIONS[harness];
      const name = defaultAgentNameForSelection(harness, {
        model: defaults.default_model,
        effort: defaults.default_effort,
        model_choices: defaults.model_choices,
        effort_choices: defaults.effort_choices,
        compaction_limit: defaults.default_compaction_limit,
      });
      expect(validateAgentName(name, [])).toEqual({ ok: true });
    });
  }

  it("new-project seed defaults remain distinct across harnesses", () => {
    const names = ALL_HARNESSES.map((harness) => {
      const defaults = DEFAULT_AGENT_SELECTIONS[harness];
      return canonicalizeForUniqueness(
        defaultAgentNameForSelection(harness, {
          model: defaults.default_model,
          effort: defaults.default_effort,
          model_choices: defaults.model_choices,
          effort_choices: defaults.effort_choices,
          compaction_limit: defaults.default_compaction_limit,
        }),
      );
    });
    expect(new Set(names).size).toBe(names.length);
  });
});

describe("modelLabel", () => {
  it("names an offered model by its picker label", () => {
    expect(modelLabel("antigravity", "three-level-model")).toBe("Three Level Model");
    expect(modelLabel("codex", "gpt-6.2-sol")).toBe("GPT-6.2 Sol");
  });

  it("names a left-out Antigravity model by its table label", () => {
    expect(modelLabel("antigravity", "left-out-model")).toBe("Left Out Model");
  });

  it("names a retired Antigravity model by its table label", () => {
    expect(modelLabel("antigravity", "retired-table-model")).toBe("Retired Table Model");
  });

  it("returns a value the table does not know verbatim", () => {
    expect(modelLabel("antigravity", "retired-model")).toBe("retired-model");
    expect(modelLabel("codex", "left-out-model")).toBe("left-out-model");
  });
});

describe("claudeModelFamilyLabel", () => {
  it("maps an observed model id to the family name the picker uses", () => {
    // The stream reports full ids; the picker is keyed by family alias, and the
    // card should name the model with the word the user selected it by.
    expect(claudeModelFamilyLabel("claude-fable-5-1")).toBe("Fable");
    expect(claudeModelFamilyLabel("claude-opus-5")).toBe("Opus");
    expect(claudeModelFamilyLabel("claude-sonnet-5")).toBe("Sonnet");
    expect(claudeModelFamilyLabel("claude-haiku-4-5-20251001")).toBe("Haiku");
  });

  it("returns an unrecognized id verbatim", () => {
    // Long, but never a guess: a future family gets its real id until the
    // picker learns the name.
    expect(claudeModelFamilyLabel("claude-zephyr-7")).toBe("claude-zephyr-7");
  });

  it("matches whole segments, not substrings", () => {
    // "opus" inside another token is not the Opus family.
    expect(claudeModelFamilyLabel("claude-opusculum-1")).toBe("claude-opusculum-1");
  });
});
