/**
 * Stand-in Antigravity models for tests that need a kind of model rather than
 * a particular one: two that take low, medium and high, one that takes only
 * medium, one that takes low and high but not medium, and one that takes no
 * effort at all, plus one left out of the
 * pickers and one retired, each taking low, medium and high. Google adds and retires
 * Antigravity models without a CLI release, and tests that used real models as
 * examples had to be rewritten each time. Real ids belong only in tests about
 * the built-in defaults.
 *
 * Vitest hoists `vi.mock` above a file's imports, so load this inside the
 * mock's factory rather than importing it at the top:
 *
 *   vi.mock("$lib/antigravityModels.json", async (importOriginal) =>
 *     (await import("<relative path>/tests/fixtures/antigravityModels")).withStandIns(importOriginal),
 *   );
 */
export const STAND_IN_ANTIGRAVITY_MODELS = [
  { value: "three-level-model", label: "Three Level Model", efforts: ["low", "medium", "high"] },
  {
    value: "other-three-level-model",
    label: "Other Three Level Model",
    efforts: ["low", "medium", "high"],
  },
  { value: "medium-only-model", label: "Medium Only Model", efforts: ["medium"] },
  { value: "low-high-model", label: "Low High Model", efforts: ["low", "high"] },
  { value: "no-effort-model", label: "No Effort Model", efforts: null },
];

export const STAND_IN_LEFT_OUT_ANTIGRAVITY_MODELS = [
  {
    value: "left-out-model",
    label: "Left Out Model",
    efforts: ["low", "medium", "high"],
    reason: "A stand-in for a model the pickers leave out.",
  },
];

export const STAND_IN_RETIRED_ANTIGRAVITY_MODELS = [
  {
    value: "retired-table-model",
    label: "Retired Table Model",
    efforts: ["low", "medium", "high"],
    reason: "A stand-in for a model agy no longer accepts.",
  },
];

type ModelTableModule = {
  default: {
    models: readonly unknown[];
    left_out: readonly unknown[];
    retired: readonly unknown[];
  };
};

/** The real model table with the stand-ins appended after each list's own models. */
export async function withStandIns(importOriginal: <T>() => Promise<T>): Promise<ModelTableModule> {
  const actual = await importOriginal<ModelTableModule>();
  return {
    ...actual,
    default: {
      ...actual.default,
      models: [...actual.default.models, ...STAND_IN_ANTIGRAVITY_MODELS],
      left_out: [...actual.default.left_out, ...STAND_IN_LEFT_OUT_ANTIGRAVITY_MODELS],
      retired: [...actual.default.retired, ...STAND_IN_RETIRED_ANTIGRAVITY_MODELS],
    },
  };
}
