<script lang="ts">
  import { CircleAlert, CircleArrowDown } from "@lucide/svelte";
  import { cn } from "$lib/utils";
  import { ICON_BUTTON_CLASS, ICON_SIZE } from "$lib/components/ui/iconButton";
  import Spinner from "$lib/components/ui/Spinner.svelte";
  import Tooltip from "$lib/components/ui/Tooltip.svelte";

  /// The Update button's look. `UpdateControl` decides what it shows.
  ///
  /// `disabled` is `aria-disabled`, not the `disabled` attribute, so hovering a
  /// disabled button still opens the tooltip that says why. The tooltip is
  /// also the accessible name, because it carries the button's state.
  type Props = {
    look: "ready" | "busy" | "error";
    disabled?: boolean;
    /// Line breaks in it are kept.
    tooltip: string;
    testid?: string;
    onclick: () => void;
    class?: string;
  };

  let { look, disabled = false, tooltip, testid, onclick, class: className }: Props = $props();
</script>

<!-- Children mode, so that a long text such as an install error wraps. -->
<Tooltip side="bottom">
  <div class="max-w-72 text-[13px] font-medium whitespace-pre-line">{tooltip}</div>
  {#snippet trigger(props)}
    <button
      {...props}
      type="button"
      onclick={() => {
        // Replaces the trigger's own click handler, which would close the
        // tooltip. Keep it, and don't add `reopen="fresh-hover"`, so a
        // refusal's text replaces the old text in place.
        if (!disabled) onclick();
      }}
      aria-label={tooltip}
      aria-disabled={disabled ? "true" : undefined}
      aria-busy={look === "busy" ? "true" : undefined}
      data-testid={testid}
      data-look={look}
      data-tauri-no-drag
      class={cn(
        ICON_BUTTON_CLASS,
        className,
        look === "ready" && "text-accent hover:text-accent",
        look === "error" && "text-status-failed hover:text-status-failed",
        disabled && look !== "ready" && "text-muted hover:text-muted",
        disabled && "cursor-not-allowed hover:bg-transparent",
        // Faded like the primitives' disabled controls; it keeps the accent so
        // it still says an update is waiting.
        disabled && look === "ready" && "opacity-50",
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
