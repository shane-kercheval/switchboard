<script lang="ts">
  import UpdateButton from "$lib/components/ui/UpdateButton.svelte";
  import { requestInstall, updates, waitingForWork } from "$lib/state/updates.svelte";
  import { UPDATE_COPY } from "$lib/updateCopy";

  /// The Update button wired to the update state: shown in `ready`,
  /// `installing`, and `reinstall_needed`, and nothing otherwise.
  type Props = {
    /// Opens Settings at the row that explains a `reinstall_needed` state.
    onOpenSettings: () => void;
    testid?: string;
    class?: string;
  };

  let { onOpenSettings, testid = "update-button", class: className }: Props = $props();

  const copy = UPDATE_COPY.button;

  const view = $derived.by(() => {
    const state = updates.state;
    if (state === null) return null;
    switch (state.type) {
      case "ready": {
        if (updates.installRequested) {
          return { look: "busy", disabled: true, tooltip: copy.installing(state.version) } as const;
        }
        const waiting = waitingForWork();
        if (waiting !== null) {
          return {
            look: "ready",
            disabled: waiting === "running",
            tooltip: copy.activeWork(state.version),
          } as const;
        }
        if (state.install_error !== null) {
          return {
            look: "ready",
            disabled: false,
            tooltip: copy.installFailed(state.install_error),
          } as const;
        }
        return { look: "ready", disabled: false, tooltip: copy.ready(state.version) } as const;
      }
      case "installing":
        return { look: "busy", disabled: true, tooltip: copy.installing(state.version) } as const;
      case "reinstall_needed":
        return { look: "error", disabled: false, tooltip: copy.reinstallNeeded } as const;
      default:
        return null;
    }
  });

  function onclick(): void {
    if (updates.state?.type === "reinstall_needed") {
      onOpenSettings();
      return;
    }
    void requestInstall();
  }
</script>

{#if view !== null}
  <UpdateButton
    look={view.look}
    disabled={view.disabled}
    tooltip={view.tooltip}
    {testid}
    {onclick}
    class={className}
  />
{/if}
