/// An agent's compaction limit: the size at which its harness replaces the
/// conversation's older messages with a summary. A limit is saved by name,
/// `auto` or a size such as `500k`, and the tables the model pickers use hold
/// what each name means for each model.
///
/// **One set of rules, in two places.** The Rust copy is in
/// `crates/harness/src/model_list.rs`, and both run the cases in
/// `desktop/tests/fixtures/compaction-limit.json`.

import type { AgentSelection, HarnessKind } from "./types";
import { formatTokens } from "./utils";
import claudeCodeModels from "./claudeCodeModels.json";
import codexModels from "./codexModels.json";

/// The limit that leaves the choice to the harness. Always an option.
export const AUTO_COMPACTION_LIMIT = "auto";

/// The limit an agent starts with, or `null` for a harness that has none.
/// Mirror of `HarnessKind::default_compaction_limit()`.
export const DEFAULT_COMPACTION_LIMIT: Record<HarnessKind, string | null> = {
  claude_code: "1m",
  codex: AUTO_COMPACTION_LIMIT,
  antigravity: null,
};

export type CompactionLimitSize = { value: string; label: string; tokens: number };

type ModelWindow = { context_window: number; auto_compaction_limit: number };
type CompactionLimitTable = {
  /// Smallest first.
  sizes: readonly CompactionLimitSize[];
  windows: ReadonlyMap<string, ModelWindow>;
};

const CLAUDE_PINNED_WINDOWS = new Map<string, ModelWindow>(
  claudeCodeModels.left_out.map((model) => [model.value, model]),
);

/// `null` for a harness with no compaction limit.
const TABLES: Record<HarnessKind, CompactionLimitTable | null> = {
  claude_code: {
    sizes: claudeCodeModels.compaction_limits,
    windows: new Map([
      ...CLAUDE_PINNED_WINDOWS,
      ...claudeCodeModels.models.flatMap(({ value, target }) => {
        const window = CLAUDE_PINNED_WINDOWS.get(target);
        return window === undefined ? [] : [[value, window] as const];
      }),
    ]),
  },
  codex: {
    sizes: codexModels.compaction_limits,
    windows: new Map(
      [...codexModels.models, ...codexModels.left_out].map((model) => [model.value, model]),
    ),
  },
  antigravity: null,
};

/// A listed model's window. The id is compared as written, so one ending in
/// `[1m]` is not listed: it can have a larger window than the same id without
/// the suffix.
function modelWindow(harness: HarnessKind, model: string | null): ModelWindow | undefined {
  return model === null ? undefined : TABLES[harness]?.windows.get(model);
}

/// The sizes that fit `model`, smallest first. Every size fits when no model is
/// set or the model is not listed.
export function fittingCompactionLimits(
  harness: HarnessKind,
  model: string | null,
): CompactionLimitSize[] {
  const contextWindow = modelWindow(harness, model)?.context_window ?? Infinity;
  return (TABLES[harness]?.sizes ?? []).filter(({ tokens }) => tokens <= contextWindow);
}

/// The tokens `auto` stands for on `model`, or `null` when no model is set or
/// the model is not listed.
export function autoCompactionLimitTokens(
  harness: HarnessKind,
  model: string | null,
): number | null {
  return modelWindow(harness, model)?.auto_compaction_limit ?? null;
}

/// The tokens `effective` stands for on `model`, where `effective` is a setting
/// in effect (`effectiveCompactionLimit`), not a saved one: a size is not
/// checked against the model here. `null` for `auto` on a model that is not
/// listed.
export function compactionLimitTokens(
  harness: HarnessKind,
  model: string | null,
  effective: string,
): number | null {
  if (effective === AUTO_COMPACTION_LIMIT) return autoCompactionLimitTokens(harness, model);
  return TABLES[harness]?.sizes.find(({ value }) => value === effective)?.tokens ?? null;
}

/// The limit in effect for an agent: its saved setting, or `auto` while its
/// model is too small for that size or the table holds no such name. With no
/// saved value it starts from the harness's default. `null` only for a harness
/// without a limit. Everything that reads an agent's limit goes
/// through this, so the saved setting is never rewritten to fit a model.
export function effectiveCompactionLimit(
  harness: HarnessKind,
  model: string | null,
  saved: string | null,
): string | null {
  if (TABLES[harness] === null) return null;
  const setting = saved ?? DEFAULT_COMPACTION_LIMIT[harness];
  const fits = fittingCompactionLimits(harness, model).some(({ value }) => value === setting);
  return fits ? setting : AUTO_COMPACTION_LIMIT;
}

/// A limit's tokens as its option names them: `400K`, `1M`. The uppercase
/// suffix sets it apart from a conversation's size, which reads `400k`.
export function formatLimit(tokens: number): string {
  return formatTokens(tokens).toUpperCase();
}

export type CompactionLimitOption = {
  value: string;
  label: string;
  tokens: number | null;
  /// The conversation is already at or over this limit.
  reached: boolean;
  disabled: boolean;
};

/// The limits an agent on `model` can take: `auto` with its number when that is
/// known, then the sizes that fit, smallest first. One that a conversation of
/// `size` tokens has reached cannot be picked, because the harness would compact
/// at once, and its label says so. `kept` is the limit in effect, which can
/// always be picked, because picking it changes nothing.
export function compactionLimitOptions(
  harness: HarnessKind,
  model: string | null,
  size: number | null,
  kept: string | null,
): CompactionLimitOption[] {
  const auto = autoCompactionLimitTokens(harness, model);
  return [
    {
      value: AUTO_COMPACTION_LIMIT,
      label: auto === null ? "Auto" : `Auto (${formatLimit(auto)})`,
      tokens: auto,
    },
    ...fittingCompactionLimits(harness, model),
  ].map(({ value, label, tokens }) => {
    const reached = tokens !== null && size !== null && tokens <= size;
    const disabled = reached && value !== kept;
    return {
      value,
      label: disabled ? `${label} · Would compact now` : label,
      tokens,
      reached,
      disabled,
    };
  });
}

/// The tokens of `selection`'s limit when a conversation of `size` tokens is
/// already at or over it, so the harness would compact on the next message.
/// `null` when there is room, or when the limit or the size is not known.
export function reachedCompactionLimit(
  harness: HarnessKind,
  selection: Pick<AgentSelection, "model" | "compaction_limit">,
  size: number | null,
): number | null {
  const effective = effectiveCompactionLimit(harness, selection.model, selection.compaction_limit);
  if (effective === null || size === null) return null;
  const tokens = compactionLimitTokens(harness, selection.model, effective);
  return tokens !== null && tokens <= size ? tokens : null;
}
