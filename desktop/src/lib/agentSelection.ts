/// The model and effort tables are shared with the MCP server through the
/// JSON imports below. Model availability depends on the harness and account.

import type { AgentSelection, AgentSelectionChanges, HarnessKind, Preferences } from "./types";
import { DEFAULT_COMPACTION_LIMIT, formatLimit, reachedCompactionLimit } from "./compactionLimit";
import { HARNESS_DEFAULT_AGENT_NAME, HARNESS_PRODUCT_NAME } from "./harnessDisplay";
import { formatTokens } from "./utils";
import antigravityModels from "./antigravityModels.json";
import claudeCodeModels from "./claudeCodeModels.json";
import codexModels from "./codexModels.json";

/// One picker option: `value` is the alias/id submitted to the backend,
/// `label` the friendlier display text.
export type SelectionOption = { label: string; value: string };

/// One Antigravity model and the levels `--effort` accepts for it, `null` for a
/// model with no effort axis.
type AntigravityModel = SelectionOption & { efforts: readonly string[] | null };

/// Antigravity's models live in `antigravityModels.json` rather than here
/// because the Rust live test `live_antigravity_model_table_matches_the_cli_model_list`
/// reads the same file and compares it with `agy`'s own list. One file means
/// the picker and the test cannot disagree about what Switchboard offers.
const ANTIGRAVITY_MODELS: readonly AntigravityModel[] = antigravityModels.models;

/// Models `agy` lists that the pickers leave out on purpose (each entry in the
/// file says why). They are never offered, but an agent or saved quick choice
/// already on one keeps dispatching while `agy` lists it, so its label and its
/// levels are kept: without the levels the effort control would offer every
/// level, and a level the model lacks fails the dispatch.
const ANTIGRAVITY_LEFT_OUT: readonly AntigravityModel[] = antigravityModels.left_out;

/// Models `agy` used to list and now refuses. Every turn on one fails, but an
/// agent saved on one still shows the model by name, with the levels it had,
/// until the user picks another.
const ANTIGRAVITY_RETIRED: readonly AntigravityModel[] = antigravityModels.retired;

/// Every Antigravity model the window can name but does not offer.
const ANTIGRAVITY_NOT_OFFERED: readonly AntigravityModel[] = [
  ...ANTIGRAVITY_LEFT_OUT,
  ...ANTIGRAVITY_RETIRED,
];

/// Per-harness model options. Every harness has a real list — Antigravity's
/// arrived with agy 1.1.19, which made `--model` a per-invocation flag.
export const MODEL_OPTIONS: Record<HarnessKind, SelectionOption[]> = {
  claude_code: claudeCodeModels.models.map(({ label, value }) => ({ label, value })),
  /// Codex has no family aliases — `-m` takes an exact id and an agent stays on
  /// it — so the labels keep the generation: a bare `Sol` would read like
  /// Claude's self-upgrading `Opus`.
  codex: codexModels.models.map(({ label, value }) => ({ label, value })),
  /// The `models` list of `antigravityModels.json`: the models `agy` lists
  /// that Switchboard offers. The file's `left_out` list holds the rest, and
  /// why each is left out; its `retired` list holds models `agy` no longer
  /// accepts. **Effort-bearing models are listed by their base
  /// slug**, not the effort-folded variant `agy models` prints
  /// (`gemini-4-neon`, not `gemini-4-neon-high`): the folded form conflicts
  /// with `--effort`, and the two-control shape is what matches every other
  /// harness here. Which levels each accepts lives in `effortOptionsFor`.
  ///
  /// The labels are agy's display names without the level. Switchboard holds
  /// the ids, converting the display names agy writes, and the turn footer
  /// shows a turn's model by its label through `modelLabel`.
  ///
  /// Fixed rather than fetched when the picker opens: `agy models` needs auth
  /// and network, which would give one harness's picker a spinner and a failure
  /// state. Google changes the list without a CLI release (Gemini 3.1 Pro and
  /// both Claude 4.6 models were gone by 1.4.2), so the live test named above
  /// is how a change gets noticed. A retired model fails pre-dispatch and costs
  /// nothing, but given with an effort `agy` reports it as `--effort is not
  /// supported for model`, not as an unknown model.
  ///
  /// Removing an entry changes what a new install is seeded with, never what a
  /// user already configured: no agent or saved preference is migrated. A
  /// persisted choice is re-appended to the picker, so it stays visible and
  /// removable rather than becoming stuck.
  antigravity: ANTIGRAVITY_MODELS.map(({ label, value }) => ({ label, value })),
};

/// Display label for a model value: the picker's own label, else a left-out or
/// retired Antigravity model's label, else the value itself (a model the table
/// does not know, such as one retired before the table kept retired models).
export function modelLabel(harness: HarnessKind, value: string): string {
  const offered = MODEL_OPTIONS[harness].find((option) => option.value === value);
  if (offered !== undefined) return offered.label;
  if (harness === "antigravity") {
    const notOffered = ANTIGRAVITY_NOT_OFFERED.find((model) => model.value === value);
    if (notOffered !== undefined) return notOffered.label;
  }
  return value;
}

/// Short display name for an *observed* Claude model id, for places too narrow
/// for the full id — the per-model weekly usage window's label on the agent
/// card. The stream reports ids like `claude-fable-5-1`, while the picker above
/// is keyed by family alias, so a hyphen-delimited segment match maps one onto
/// the other and the card names the model with the same word the user selected
/// it by. Segment match rather than substring so a family name can't be found
/// inside an unrelated token. An unrecognized id falls through verbatim: long,
/// but never wrong, and the cell's tooltip has room for it.
export function claudeModelFamilyLabel(modelId: string): string {
  const segments = new Set(modelId.split("-"));
  for (const option of MODEL_OPTIONS.claude_code) {
    if (segments.has(option.value)) return option.label;
  }
  return modelId;
}

/// Display names for every effort level any harness accepts.
const EFFORT_LABELS: Record<string, string> = {
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "XHigh",
  max: "Max",
  ultra: "Ultra",
};

function effortOptions(levels: readonly string[]): SelectionOption[] {
  return levels.map((value) => ({ label: EFFORT_LABELS[value] ?? value, value }));
}

/// Effort quick choices offered by the window for each harness.
export const EFFORT_OPTIONS: Record<HarnessKind, SelectionOption[]> = {
  claude_code: effortOptions(claudeCodeModels.efforts),
  codex: effortOptions(codexModels.efforts),
  antigravity: effortOptions(["low", "medium", "high", "xhigh"]),
};

type ModelEffortTable = ReadonlyMap<string, readonly string[] | null>;

function effortTable(
  models: readonly { value: string; efforts: readonly string[] | null }[],
): ModelEffortTable {
  return new Map(models.map(({ value, efforts }) => [value, efforts]));
}

const CLAUDE_PINNED_EFFORTS = effortTable(claudeCodeModels.left_out);
const MODEL_EFFORTS: Record<HarnessKind, ModelEffortTable> = {
  claude_code: new Map([
    ...CLAUDE_PINNED_EFFORTS,
    ...claudeCodeModels.models.map(
      ({ value, target }) => [value, CLAUDE_PINNED_EFFORTS.get(target) ?? null] as const,
    ),
  ]),
  codex: effortTable([...codexModels.models, ...codexModels.left_out]),
  antigravity: effortTable([...ANTIGRAVITY_MODELS, ...ANTIGRAVITY_NOT_OFFERED]),
};

export type EffortSupport =
  | { kind: "known"; options: SelectionOption[] }
  | { kind: "none" }
  | { kind: "unknown"; options: SelectionOption[] };

export function effortSupportFor(harness: HarnessKind, model: string | null): EffortSupport {
  if (model === null || model === "") {
    return harness === "antigravity"
      ? { kind: "none" }
      : { kind: "unknown", options: EFFORT_OPTIONS[harness] };
  }
  const id =
    harness === "claude_code" && model.endsWith("[1m]") ? model.slice(0, -"[1m]".length) : model;
  const levels = MODEL_EFFORTS[harness].get(id);
  if (levels === undefined) return { kind: "unknown", options: EFFORT_OPTIONS[harness] };
  if (levels === null) return { kind: "none" };
  return {
    kind: "known",
    options: EFFORT_OPTIONS[harness].filter((option) => levels.includes(option.value)),
  };
}

export function effortOptionsFor(
  harness: HarnessKind,
  model: string | undefined,
): SelectionOption[] {
  const support = effortSupportFor(harness, model ?? null);
  return support.kind === "none" ? [] : support.options;
}

/// Whether this harness/model pair **requires** an effort to dispatch.
///
/// Antigravity-only, and the window's rule rather than the CLI's: `agy` has
/// accepted a bare axis-bearing model since 1.3.4 (it picks the model's default
/// level), but the window's pickers always store a level for one, so they offer
/// no "Default" for those. Core does not enforce it, so an agent whose effort
/// was cleared through MCP dispatches a bare model and `agy` picks its default.
/// Every other harness treats effort as optional — an unset effort means "pass
/// no flag, let the harness choose".
export function effortIsRequired(harness: HarnessKind, model: string | undefined): boolean {
  return harness === "antigravity" && effortSupportFor(harness, model ?? null).kind === "known";
}

/// Built-in fallback used until persisted preferences load. This same shape is
/// also the reset value for a missing `agent_defaults` key; once loaded, Add
/// Agent and new-project seeding read the user's preferences directly.
export const DEFAULT_AGENT_SELECTIONS: Preferences["agent_defaults"] = {
  claude_code: {
    model_choices: ["fable", "opus"],
    effort_choices: ["xhigh", "medium"],
    default_model: "opus",
    default_effort: "xhigh",
    default_compaction_limit: DEFAULT_COMPACTION_LIMIT.claude_code,
  },
  codex: {
    model_choices: ["gpt-6.3-astra", "gpt-6.2-sol"],
    effort_choices: ["xhigh", "medium"],
    default_model: "gpt-6.2-sol",
    default_effort: "xhigh",
    default_compaction_limit: DEFAULT_COMPACTION_LIMIT.codex,
  },
  // The window always stores an effort for a model with an effort axis (see
  // `effortIsRequired`), so the selected model must take the selected effort:
  // Neon takes `xhigh`, Carbon does not. Mirrored by the Rust built-in in
  // `preferences.rs`.
  antigravity: {
    model_choices: ["gemini-4-carbon", "gemini-4-neon"],
    effort_choices: ["xhigh", "medium"],
    default_model: "gemini-4-neon",
    default_effort: "xhigh",
    default_compaction_limit: DEFAULT_COMPACTION_LIMIT.antigravity,
  },
};

/// A model-derived name stops describing an agent once it can switch between
/// multiple model or effort choices. Keep that case stable and harness-shaped instead. This map is
/// intentionally explicit rather than slugging display labels: agent names are
/// persisted identifiers, and a future label edit must not rename the default.
const MULTI_CHOICE_AGENT_NAME: Record<HarnessKind, string> = {
  claude_code: "claude",
  codex: "codex",
  antigravity: "antigravity",
};

export function activatableEffortValues(
  selection: AgentSelection,
  harness: HarnessKind,
): Set<string> {
  const support = effortSupportFor(harness, selection.model);
  if (support.kind === "none") return new Set();
  if (support.kind === "unknown") return new Set(selection.effort_choices);
  const valid = new Set(support.options.map((option) => option.value));
  return new Set(selection.effort_choices.filter((effort) => valid.has(effort)));
}

/// Every level `agy`'s `--effort` parser knows, lowest first, matching
/// `EFFORT_LEVELS` in `crates/harness/src/antigravity/mod.rs`. The picker offers
/// only the levels some model takes; `max` is here so an agent set to it over
/// MCP ranks above `xhigh`.
const ANTIGRAVITY_LEVEL_ORDER: readonly string[] = ["low", "medium", "high", "xhigh", "max"];
const REASONING_EFFORT_ORDER: readonly string[] = [...ANTIGRAVITY_LEVEL_ORDER, "ultra"];

export type ModelChangeResolution =
  | { ok: true; selection: AgentSelection }
  | { ok: false; reason: string };

export function resolveModelChange(
  selection: AgentSelection,
  harness: HarnessKind,
  model: string,
): ModelChangeResolution {
  const support = effortSupportFor(harness, model);
  if (support.kind === "none") {
    return { ok: true, selection: { ...selection, model, effort: null } };
  }
  if (support.kind === "unknown") return { ok: true, selection: { ...selection, model } };
  const effortRequired = effortIsRequired(harness, model);
  const valid = new Set(support.options.map((option) => option.value));
  if (selection.effort === null ? !effortRequired : valid.has(selection.effort)) {
    return { ok: true, selection: { ...selection, model } };
  }
  // The nearest accepted quick choice at or below the current level, else the
  // lowest: a switch to a model that stops at `high` should not drop an `xhigh`
  // agent to `low`. An unset or unknown level has no rank.
  const levelOrder = harness === "antigravity" ? ANTIGRAVITY_LEVEL_ORDER : REASONING_EFFORT_ORDER;
  const accepted = levelOrder.filter(
    (level) => valid.has(level) && selection.effort_choices.includes(level),
  );
  const current = selection.effort === null ? -1 : levelOrder.indexOf(selection.effort);
  const effort =
    accepted.filter((level) => levelOrder.indexOf(level) <= current).at(-1) ?? accepted[0];
  if (effort === undefined && effortRequired) {
    return {
      ok: false,
      reason: "No configured reasoning effort is compatible with that model.",
    };
  }
  return { ok: true, selection: { ...selection, model, effort: effort ?? null } };
}

/// What a switch to `selection`'s model would do to a conversation of `size`
/// tokens, or `null` when the limit there leaves room or is not known.
export function modelSwitchNote(
  harness: HarnessKind,
  selection: Pick<AgentSelection, "model" | "compaction_limit">,
  size: number | null,
): string | null {
  const limit = reachedCompactionLimit(harness, selection, size);
  if (limit === null || size === null || selection.model === null) return null;
  return `${HARNESS_PRODUCT_NAME[harness]} may replace older messages with a summary on the next message: the conversation is ${formatTokens(size)} tokens, and the limit on ${modelLabel(harness, selection.model)} is ${formatLimit(limit)}.`;
}

function sameChoices(a: string[], b: string[]): boolean {
  return a.length === b.length && a.every((value, i) => value === b[i]);
}

/// The parts of `after` that differ from `before`, which is all a save sends.
/// `before` is what the user started from — the record when they opened the
/// editor or clicked the chip — so a setting another client changed since then
/// is not sent back over that client's change.
export function selectionChanges(
  before: AgentSelection,
  after: AgentSelection,
): AgentSelectionChanges {
  const changes: AgentSelectionChanges = {};
  if (after.model !== before.model) changes.model = after.model;
  if (after.effort !== before.effort) changes.effort = after.effort;
  if (!sameChoices(after.model_choices, before.model_choices)) {
    changes.model_choices = after.model_choices;
  }
  if (!sameChoices(after.effort_choices, before.effort_choices)) {
    changes.effort_choices = after.effort_choices;
  }
  if (after.compaction_limit !== before.compaction_limit) {
    changes.compaction_limit = after.compaction_limit;
  }
  return changes;
}

export function selectionIsValid(selection: AgentSelection, harness: HarnessKind): boolean {
  const support = effortSupportFor(harness, selection.model);
  if (support.kind !== "known") return true;
  return selection.effort === null
    ? !effortIsRequired(harness, selection.model ?? undefined)
    : support.options.some((option) => option.value === selection.effort);
}

export type NewAgentSelectionResolution =
  | { ok: true; selection: AgentSelection }
  | { ok: false; selection: AgentSelection; reason: string };

/// Convert independent axis defaults into the pair a new agent can dispatch.
/// A default effort remains meaningful in Settings even while the default
/// model has no effort axis; only this creation boundary clears or resolves it.
export function selectionForNewAgent(
  defaults: Preferences["agent_defaults"][HarnessKind],
  harness: HarnessKind,
): NewAgentSelectionResolution {
  const selection: AgentSelection = {
    model: defaults.default_model,
    effort: defaults.default_effort,
    model_choices: [...defaults.model_choices],
    effort_choices: [...defaults.effort_choices],
    compaction_limit: defaults.default_compaction_limit,
  };
  if (selection.model === null) {
    return {
      ok: true,
      selection: harness === "antigravity" ? { ...selection, effort: null } : selection,
    };
  }
  const resolved = resolveModelChange(selection, harness, selection.model);
  if (resolved.ok) return resolved;
  return {
    ok: false,
    selection,
    reason: "No configured reasoning effort is compatible with the starting model.",
  };
}

/// The model-derived agent name for a single-choice create, with effort appended
/// where the harness has that axis (`opus-high`, `gpt-5-5-medium`, …).
/// Harnesses with no concrete model to name after fall back to the bare harness
/// name: an agent created without a concrete model (it
/// picks up whatever model was last used).
///
/// The result is **guaranteed** to be a valid agent name. Model ids are
/// vendor-shaped strings this module is built to edit as models ship/sunset
/// (`gpt-5.5`, a future `provider/model`, …), so rather than trust the current
/// curated values to be clean we slugify: every run of characters outside the
/// agent-name charset (letters/digits/`-`/`_`, mirroring
/// `nameValidation.ALLOWED_NAME`) collapses to a single `-`, leading/trailing
/// separators are trimmed, and an empty result falls back to the harness slug.
export function defaultAgentName(
  harness: HarnessKind,
  model: string | undefined,
  effort: string | undefined,
): string {
  if (!model) return HARNESS_DEFAULT_AGENT_NAME[harness];
  const raw = effort ? `${model}-${effort}` : model;
  const slug = raw.replace(/[^A-Za-z0-9_-]+/g, "-").replace(/^-+|-+$/g, "");
  return slug === "" ? HARNESS_DEFAULT_AGENT_NAME[harness] : slug;
}

/// The quick-choice-aware create name shared by the dialog and new-project seeding.
/// An agent with multiple choices uses its short harness name because no single
/// model/effort pair describes it.
export function defaultAgentNameForSelection(
  harness: HarnessKind,
  selection: AgentSelection,
): string {
  return selection.model_choices.length > 1 || selection.effort_choices.length > 1
    ? MULTI_CHOICE_AGENT_NAME[harness]
    : defaultAgentName(harness, selection.model ?? undefined, selection.effort ?? undefined);
}
