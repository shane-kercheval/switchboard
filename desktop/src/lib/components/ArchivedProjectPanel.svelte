<script lang="ts">
  import Button from "$lib/components/ui/Button.svelte";
  import WorkflowRunPanel from "$lib/components/WorkflowRunPanel.svelte";
  import { projectArchiveUpdates, setProjectArchived } from "$lib/state/workspace.svelte";
  import { workflowRuns } from "$lib/state/workflows.svelte";
  import type { ProjectId } from "$lib/types";

  let { projectId }: { projectId: ProjectId } = $props();
  const update = $derived(projectArchiveUpdates[projectId]);
  const run = $derived(workflowRuns[projectId]?.[0]);
</script>

<div class="bg-raised px-4 pt-2 pb-4" data-testid="archived-project-panel">
  {#if run !== undefined}
    {#key run.run_id}
      <WorkflowRunPanel {projectId} {run} />
    {/key}
  {/if}
  <div
    class="border-border flex flex-wrap items-center justify-between gap-3 rounded-xl border p-3"
  >
    <p class="text-muted text-sm">This project is archived. Unarchive it to start work.</p>
    <Button
      size="sm"
      disabled={update?.pending === true}
      onclick={() => void setProjectArchived(projectId, false).catch(() => undefined)}
    >
      {update?.pending === true ? "Unarchiving…" : "Unarchive"}
    </Button>
    {#if update?.error}
      <p class="text-status-failed w-full text-xs" role="status">{update.error}</p>
    {/if}
  </div>
</div>
