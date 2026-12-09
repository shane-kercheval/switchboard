<script lang="ts">
  import { CircleAlert, CircleArrowDown } from "@lucide/svelte";
  import { cn } from "$lib/utils";
  import { ICON_BUTTON_CLASS, ICON_SIZE } from "$lib/components/ui/iconButton";
  import Spinner from "$lib/components/ui/Spinner.svelte";
  import Tooltip from "$lib/components/ui/Tooltip.svelte";

  /// The Update button's look. `UpdateControl` decides what it shows.
  ///
  /// `disabled` is `aria-disabled`, not the `disabled` attribute, so hovering a
  /// disabled button still opens the tooltip that says why.
  type Props = {
    look: "ready" | "busy" | "error";
    disabled?: boolean;
    label: string;
    tooltip: string;
    testid?: string;
    onclick: () => void;
    class?: string;
  };

  let {
    look,
    disabled = false,
    label,
    tooltip,
    testid,
    onclick,
    class: className,
  }: Props = $props();
</script>

<!-- Children mode, so that a long text such as an install error wraps. -->
<Tooltip side="bottom">
  <div class="max-w-72 text-[13px] font-medium">{tooltip}</div>
  {#snippet trigger(props)}
    <button
      {...props}
      type="button"
      onclick={() => {
        if (!disabled) onclick();
      }}
      aria-label={label}
      aria-disabled={disabled ? "true" : undefined}
      aria-busy={look === "busy" ? "true" : undefined}
      data-testid={testid}
      data-look={look}
      data-tauri-no-drag
      class={cn(
        ICON_BUTTON_CLASS,
        className,
        look === "ready" && "text-accent hover:text-accent",
        look === "error" && "text-destructive hover:text-destructive",
        disabled && "text-muted hover:text-muted cursor-not-allowed hover:bg-transparent",
      )}
    >
      {#if look === "busy"}
        <Spinner class="h-3.5 w-3.5" />
      {:else if look === "error"}
        <CircleAlert size={ICON_SIZE} strokeWidth={1.5} aria-hidden="true" />
      {:else}
        <CircleArrowDown size={ICON_SIZE} strokeWidth={1.5} aria-hidden="true" />
      {/if}
    </button>
  {/snippet}
</Tooltip>
