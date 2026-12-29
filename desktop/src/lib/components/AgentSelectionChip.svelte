<script lang="ts">
  import { Check, ChevronsUpDown } from "@lucide/svelte";
  import type { AgentSelection, HarnessKind } from "$lib/types";
  import {
    EFFORT_OPTIONS,
    activatableEffortValues,
    modelLabel,
    modelSwitchNote,
    resolveModelChange,
    type SelectionOption,
  } from "$lib/agentSelection";
  import {
    AUTO_COMPACTION_LIMIT,
    compactionLimitOptions,
    effectiveCompactionLimit,
  } from "$lib/compactionLimit";
  import DropdownMenu from "$lib/components/ui/DropdownMenu.svelte";
  import DropdownMenuItem from "$lib/components/ui/DropdownMenuItem.svelte";
  import Tooltip from "$lib/components/ui/Tooltip.svelte";
  import { cn, formatTokens } from "$lib/utils";

  type Axis = "model" | "effort" | "limit";
  type Props = {
    axis: Axis;
    harness: HarnessKind;
    selection: AgentSelection;
    /// The tokens in the agent's conversation, for the limits it has already
    /// reached: a model's gets a note, and one in the limit menu is unavailable.
    currentSize?: number | null;
    busy?: boolean;
    onActivate: (selection: AgentSelection) => void;
  };

  let { axis, harness, selection, currentSize = null, busy = false, onActivate }: Props = $props();

  const limitInEffect = $derived(
    effectiveCompactionLimit(harness, selection.model, selection.compaction_limit),
  );
  const limitOptions = $derived(
    compactionLimitOptions(harness, selection.model, currentSize, limitInEffect),
  );
  const values = $derived(
    {
      model: selection.model_choices,
      effort: selection.effort_choices,
      limit: limitOptions.map(({ value }) => value),
    }[axis],
  );
  const current = $derived(
    { model: selection.model, effort: selection.effort, limit: limitInEffect }[axis],
  );
  const activatableEfforts = $derived(activatableEffortValues(selection, harness));
  // One configured current choice is metadata, two preserve the old one-click
  // swap, and larger sets use a menu so activation never depends on cycling order.
  const presentation = $derived(
    values.length >= 3
      ? "menu"
      : values.length === 1 && values[0] === current
        ? "static"
        : "toggle",
  );

  function label(value: string | null): string {
    if (value === null) return "Harness default";
    if (axis === "model") return modelLabel(harness, value);
    if (axis === "limit") {
      return limitOptions.find((option) => option.value === value)?.label ?? value;
    }
    return (
      EFFORT_OPTIONS[harness].find((option: SelectionOption) => option.value === value)?.label ??
      value
    );
  }

  const axisName = $derived(axis === "model" ? "model" : "reasoning effort");
  const currentDescription = $derived(
    axis === "limit"
      ? `Compaction limit: ${label(current)}`
      : `Current ${axisName}: ${label(current)}`,
  );
  const menuDescription = $derived(
    axis === "limit" ? currentDescription : `${currentDescription}. Choose ${axisName}.`,
  );
  /// Auto's number is left to the description, because the card has little room.
  const chipText = $derived(
    axis === "limit" && current === AUTO_COMPACTION_LIMIT ? "Auto" : label(current),
  );

  function resultFor(
    value: string,
  ): { ok: true; selection: AgentSelection } | { ok: false; reason: string } {
    if (axis === "model") {
      const result = resolveModelChange(selection, harness, value);
      return result.ok
        ? result
        : { ok: false, reason: `${result.reason} Open Model settings to add one.` };
    }
    if (axis === "limit") {
      const reached = limitOptions.some((option) => option.value === value && option.disabled);
      if (reached && currentSize !== null) {
        return { ok: false, reason: `The conversation is ${formatTokens(currentSize)} tokens.` };
      }
      return { ok: true, selection: { ...selection, compaction_limit: value } };
    }
    if (!activatableEfforts.has(value)) {
      return { ok: false, reason: "Unavailable for the current model" };
    }
    return { ok: true, selection: { ...selection, effort: value } };
  }

  function activate(value: string): void {
    if (busy || value === current) return;
    const result = resultFor(value);
    if (result.ok) onActivate(result.selection);
  }

  function directTarget(): string | null {
    const alternatives = values.filter((value) => value !== current);
    // An unavailable alternative supplies the disabled control's explanation.
    return (
      alternatives.find((value) => resultFor(value).ok) ?? alternatives[0] ?? values[0] ?? null
    );
  }

  function activationLabel(value: string): string {
    const base = label(value);
    const result = resultFor(value);
    if (axis !== "model" || !result.ok) return base;
    return [
      base,
      effortNote(result.selection.effort),
      modelSwitchNote(harness, result.selection, currentSize),
    ]
      .filter((part) => part !== null)
      .join(" — ");
  }

  function effortNote(effort: string | null): string | null {
    if (effort === selection.effort) return null;
    if (effort === null) return "reasoning effort cleared";
    const effortLabel =
      EFFORT_OPTIONS[harness].find((option) => option.value === effort)?.label ?? effort;
    return `effort becomes ${effortLabel}`;
  }

  // The model's compaction note is a full sentence, so it wraps. The other
  // controls carry none.
  const tooltipClass = $derived(
    cn("text-[13px] font-medium", axis === "model" && "max-w-xs break-words"),
  );
  const menuClass = $derived(
    cn("min-w-28 rounded-md p-0.5 text-xs", axis === "model" && "max-w-xs break-words"),
  );

  const CHIP_CLASS =
    "bg-panel text-muted inline-flex min-w-0 items-center rounded-full px-2 py-0.5 text-[11px] leading-4";
</script>

{#if presentation === "static"}
  <Tooltip label={currentDescription} side="top" focusable={false} disableHoverableContent>
    {#snippet trigger(props)}
      <span
        {...props}
        class={cn(CHIP_CLASS, "cursor-default")}
        aria-label={currentDescription}
        data-testid={`agent-${axis}-chip`}
      >
        <span class="truncate">{chipText}</span>
      </span>
    {/snippet}
  </Tooltip>
{:else if presentation === "toggle"}
  {@const target = directTarget()}
  {@const result = target === null ? null : resultFor(target)}
  <Tooltip side="top" disableHoverableContent disabled={busy} reopen="fresh-hover">
    {#snippet trigger(props)}
      <button
        {...props}
        type="button"
        class={cn(
          CHIP_CLASS,
          "hover:bg-hover hover:text-fg gap-1 transition-colors",
          busy && "cursor-default opacity-60",
          result?.ok === false && "cursor-not-allowed opacity-60",
        )}
        disabled={busy || target === null || result?.ok === false}
        aria-label={`${currentDescription}. Switch to ${target === null ? "another choice" : activationLabel(target)}`}
        data-testid={`agent-${axis}-chip`}
        onclick={() => {
          if (target !== null) activate(target);
        }}
      >
        <span class="truncate">{chipText}</span>
        <ChevronsUpDown size={10} strokeWidth={1.8} class="shrink-0" aria-hidden="true" />
      </button>
    {/snippet}
    <div class={tooltipClass}>
      {result?.ok === false
        ? result.reason
        : `Switch to ${target === null ? "another choice" : activationLabel(target)}`}
    </div>
  </Tooltip>
{:else}
  <DropdownMenu
    triggerClass={cn(
      CHIP_CLASS,
      "hover:bg-hover hover:text-fg gap-1 transition-colors",
      busy && "pointer-events-none opacity-60",
    )}
    triggerLabel={menuDescription}
    triggerTestid={`agent-${axis}-chip`}
    triggerDisabled={busy}
    tooltipLabel={menuDescription}
    tooltipSide="top"
    contentTestid={`agent-${axis}-menu`}
    contentClass={menuClass}
    align="start"
  >
    {#snippet trigger()}
      <span class="truncate">{chipText}</span>
      <ChevronsUpDown size={10} strokeWidth={1.8} class="shrink-0" aria-hidden="true" />
    {/snippet}
    {#each values.filter((value) => axis === "limit" || value !== current) as value (value)}
      {@const result = resultFor(value)}
      <DropdownMenuItem
        onSelect={() => activate(value)}
        disabled={busy || !result.ok}
        tooltip={!result.ok ? result.reason : null}
        class="gap-2 rounded px-2 py-1 leading-4"
        data-testid={`agent-${axis}-option-${value}`}
      >
        {activationLabel(value)}{#if value === current}<span class="sr-only">, current</span>
          <Check size={12} strokeWidth={2} class="ml-auto shrink-0" aria-hidden="true" />
        {/if}
      </DropdownMenuItem>
    {/each}
  </DropdownMenu>
{/if}
