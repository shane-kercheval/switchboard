<script lang="ts">
  import type { ProjectId, WorkflowRunInfo } from "$lib/types";
  import StopIcon from "$lib/components/ui/StopIcon.svelte";
  import WorkflowSteps from "$lib/components/WorkflowSteps.svelte";
  import { abandonRun, cancelRun } from "$lib/state/workflows.svelte";

  let { projectId, run }: { projectId: ProjectId; run: WorkflowRunInfo } = $props();
  let workflowRunError = $state<string | null>(null);

  async function stopWorkflowRun(): Promise<void> {
    workflowRunError = null;
    try {
      await cancelRun(run.run_id);
    } catch (err) {
      workflowRunError = `Couldn't stop the workflow: ${err instanceof Error ? err.message : String(err)}`;
    }
  }

  async function dismissWorkflowRun(): Promise<void> {
    workflowRunError = null;
    try {
      await abandonRun(projectId, run.run_id);
    } catch (err) {
      workflowRunError = `Couldn't dismiss the workflow: ${err instanceof Error ? err.message : String(err)}`;
    }
  }
</script>

<div
  class="border-border bg-raised rounded-xl border p-3 shadow-[0_10px_32px_rgba(0,0,0,0.08)]"
  data-testid="workflow-run-live"
  data-run-status={run.status}
>
  <div class="mb-2 flex items-center justify-between gap-2">
    <span class="text-fg min-w-0 truncate text-sm font-semibold">{run.workflow}</span>
    {#if run.status === "running"}
      <button
        type="button"
        data-testid="workflow-run-stop"
        onclick={() => void stopWorkflowRun()}
        aria-label="Stop workflow"
        class="text-muted hover:bg-status-failed-soft/70 hover:text-status-failed focus-visible:ring-focus inline-flex h-7 shrink-0 items-center gap-1 rounded-full px-2 text-xs transition-colors focus-visible:ring-1 focus-visible:outline-none"
      >
        <StopIcon class="size-4" />
        Stop
      </button>
    {:else}
      <button
        type="button"
        data-testid="workflow-run-dismiss"
        onclick={() => void dismissWorkflowRun()}
        class="text-muted hover:bg-panel hover:text-fg focus-visible:ring-focus inline-flex h-7 shrink-0 items-center rounded-full px-2.5 text-xs transition-colors focus-visible:ring-1 focus-visible:outline-none"
      >
        Dismiss
      </button>
    {/if}
  </div>
  {#if run.steps.length > 0}
    <WorkflowSteps
      steps={run.steps}
      mode="live"
      current={run.step}
      status={run.status}
      reason={run.reason}
    />
  {:else}
    <!-- Steps absent (legacy run file, or a brief pre-refresh window): fall back
       to a count line so the view is never empty. -->
    <p class="text-muted text-sm" data-testid="workflow-run-fallback">
      Step {run.step + 1} of {run.total}{#if run.status !== "running"}
        · {run.status}{/if}
    </p>
    {#if run.reason}
      <p
        class="text-status-failed mt-1 text-xs break-words whitespace-pre-line"
        data-testid="workflow-run-reason"
      >
        {run.reason}
      </p>
    {/if}
  {/if}
  {#if workflowRunError}
    <p class="text-status-failed mt-2 text-xs" data-testid="workflow-run-error">
      {workflowRunError}
    </p>
  {/if}
</div>
