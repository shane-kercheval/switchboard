<script lang="ts">
  import Button from "$lib/components/ui/Button.svelte";
  import UpdateControl from "$lib/components/UpdateControl.svelte";
  import { checkForUpdate, openExternalUrl } from "$lib/api";
  import { updates, waitingForWork } from "$lib/state/updates.svelte";
  import { UPDATE_COPY, UPDATE_LINKS } from "$lib/updateCopy";

  /// The Settings row for updates: the running version, the update state in
  /// words, and the actions that state allows.
  const copy = UPDATE_COPY.settings;

  const state = $derived(updates.state);
  /// The offered release's page, or else the newest published one's. Absent
  /// in `reinstall_needed`, whose "Download the latest release" link opens
  /// that same page.
  const whatsNewUrl = $derived.by(() => {
    if (state === null || state.type === "reinstall_needed") return null;
    if (state.type === "downloading" || state.type === "ready" || state.type === "installing") {
      return UPDATE_LINKS.release(state.version);
    }
    return UPDATE_LINKS.latest;
  });
  const canCheck = $derived(
    state !== null &&
      (state.type === "idle" ||
        state.type === "checking" ||
        state.type === "downloading" ||
        state.type === "failed"),
  );
  const checkRunning = $derived(
    state !== null && (state.type === "checking" || state.type === "downloading"),
  );

  function formatLastChecked(iso: string): string {
    return new Date(iso).toLocaleString(undefined, {
      month: "short",
      day: "numeric",
      hour: "numeric",
      minute: "2-digit",
    });
  }

  function open(url: string): void {
    void openExternalUrl(url).catch((err: unknown) => {
      console.warn("[switchboard] could not open the release page", err);
    });
  }

  function check(): void {
    void checkForUpdate().catch((err: unknown) => {
      console.warn("[switchboard] could not start an update check", err);
    });
  }
</script>

{#if state !== null}
  <div class="space-y-2" data-testid="update-settings" data-state={state.type}>
    {#if updates.runningVersion !== null}
      <p class="text-fg text-sm" data-testid="update-running-version">
        {copy.runningVersion(updates.runningVersion)}
      </p>
    {/if}
    <div class="text-muted space-y-1 text-sm leading-relaxed" data-testid="update-status">
      {#if state.type === "unavailable"}
        <p>{copy.builtFromSource}</p>
      {:else if state.type === "idle"}
        {#if state.last_checked === null}
          <p>{copy.notCheckedYet}</p>
        {:else}
          <p>
            {copy.upToDate}
            {copy.lastChecked(formatLastChecked(state.last_checked))}
          </p>
        {/if}
      {:else if state.type === "checking"}
        <p>{copy.checking}</p>
      {:else if state.type === "downloading"}
        <p>{copy.downloading(state.version)}</p>
      {:else if state.type === "failed"}
        <p class="text-status-failed" data-testid="update-failure">
          {state.stage === "check" ? copy.checkFailed : copy.downloadFailed}
        </p>
        <p class="text-xs" data-testid="update-failure-detail">{state.message}</p>
      {:else if state.type === "ready"}
        <p>{copy.ready(state.version)}</p>
        {#if waitingForWork() !== null}
          <p data-testid="update-waiting-for-work">{copy.waitingForWork}</p>
        {/if}
        {#if state.install_error !== null}
          <p class="text-status-failed" data-testid="update-install-failure">
            {copy.installFailedCauses}
          </p>
          <p class="text-xs" data-testid="update-failure-detail">{state.install_error}</p>
        {/if}
      {:else if state.type === "installing"}
        <p>{copy.installing(state.version)}</p>
      {:else if state.type === "reinstall_needed"}
        <p class="text-status-failed" data-testid="update-reinstall-needed">
          {copy.reinstallNeeded}
        </p>
        <p class="text-xs" data-testid="update-failure-detail">{state.message}</p>
      {/if}
    </div>
    <div class="flex items-center gap-3">
      {#if canCheck}
        <Button
          variant="secondary"
          size="sm"
          data-testid="update-check"
          disabled={checkRunning}
          onclick={check}
        >
          {copy.checkForUpdates}
        </Button>
      {/if}
      {#if state.type === "ready" || state.type === "installing"}
        <UpdateControl testid="update-settings-button" onOpenSettings={() => {}} />
      {/if}
      {#if whatsNewUrl !== null}
        <button
          type="button"
          class="text-accent text-sm hover:underline"
          data-testid="update-whats-new"
          onclick={() => open(whatsNewUrl)}
        >
          {copy.whatsNew}
        </button>
      {/if}
      {#if state.type === "reinstall_needed"}
        <button
          type="button"
          class="text-accent text-sm hover:underline"
          data-testid="update-download-latest"
          onclick={() => open(UPDATE_LINKS.latest)}
        >
          {copy.downloadLatest}
        </button>
      {/if}
    </div>
  </div>
{/if}
