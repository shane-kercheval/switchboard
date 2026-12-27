<script lang="ts">
  /// The *action* row for a manual context compaction — the user asking the
  /// harness to summarize the conversation so far and continue from the summary.
  ///
  /// A sibling of `CompactionMarker.svelte` in visual language (borderless,
  /// history icon, one-line label, muted detail) but not in content: that one is
  /// the harness's own recap, this one is what Switchboard did. It has a
  /// success/failure state, which the marker has none of, and the two render
  /// beside each other after a completed compaction.
  ///
  /// Ungrouped by construction — a compaction has no prompt above it, because it
  /// is not something the user said.
  import { History } from "@lucide/svelte";
  import { cn, formatTokens } from "$lib/utils";

  let {
    status,
    before,
    after,
    error,
  }: {
    status: "streaming" | "complete" | "failed" | "cancelled";
    /// Context occupancy before and after, when the turn reported any. Rendered
    /// **whenever both are present, whatever the status** — a compaction that
    /// succeeded and then exited non-zero terminates `failed` while legitimately
    /// carrying its post-compaction occupancy, and the sidebar bar moves on that
    /// same usage. Without the counts the row would say "failed" with no numbers
    /// while the bar dropped, which reads as a contradiction.
    before?: number;
    after?: number;
    /// The harness's own explanation, when it declined or broke.
    error?: string;
  } = $props();

  const failed = $derived(status === "failed");

  const counts = $derived(
    before !== undefined && after !== undefined
      ? `${formatTokens(before)} → ${formatTokens(after)} tokens`
      : undefined,
  );

  const label = $derived.by(() => {
    switch (status) {
      case "streaming":
        return "Compacting context…";
      case "complete":
        return "Context compacted";
      case "cancelled":
        return "Compaction cancelled";
      case "failed":
        return error === undefined || error.trim() === ""
          ? "Compaction failed"
          : `Compaction failed: ${error.trim()}`;
    }
  });
</script>

<div
  class={cn(
    "flex min-h-7 gap-2 px-1.5 text-xs",
    failed ? "items-start py-1.5" : "items-center py-1",
  )}
  data-testid="compaction-turn"
  data-status={status}
>
  <History class={cn("text-muted h-3.5 w-3.5 shrink-0", failed && "mt-px")} aria-hidden="true" />
  {#if failed}
    <!-- The reason can be a paragraph, so the counts take their own line instead
         of competing with it for width. -->
    <div class="min-w-0">
      <div
        class="text-status-failed font-medium break-words whitespace-pre-line"
        data-testid="compaction-turn-label"
      >
        {label}
      </div>
      {#if counts !== undefined}
        <div class="text-muted" data-testid="compaction-turn-counts">{counts}</div>
      {/if}
    </div>
  {:else}
    <span class="text-fg shrink-0 font-medium" data-testid="compaction-turn-label">{label}</span>
    {#if counts !== undefined}
      <span class="text-muted min-w-0 truncate" data-testid="compaction-turn-counts"
        >· {counts}</span
      >
    {/if}
  {/if}
</div>
