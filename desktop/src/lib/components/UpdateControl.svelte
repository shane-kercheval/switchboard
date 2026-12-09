<script lang="ts">
  import UpdateButton from "$lib/components/ui/UpdateButton.svelte";
  import { installUpdate, UpdateInstallError } from "$lib/api";
  import { updates } from "$lib/state/updates.svelte";
  import { anyProjectBusy } from "$lib/state/workspace.svelte";
  import { UPDATE_COPY } from "$lib/updateCopy";

  /// The Update button wired to the update state: shown in `ready`,
  /// `installing`, and `reinstall_needed`, and nothing otherwise.
  ///
  /// Only the window's own observation of work disables the button. The
  /// backend's checks are the authority, and a refusal from them shows the
  /// same text but leaves the button enabled, because work the window does
  /// not see can end without any event that would enable it again.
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
        if (anyProjectBusy.value) {
          return {
            look: "ready",
            disabled: true,
            tooltip: copy.activeWork(state.version),
          } as const;
        }
        if (updates.refusedAtSeq === updates.seq) {
          return {
            look: "ready",
            disabled: false,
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

  async function install(): Promise<void> {
    updates.installRequested = true;
    updates.refusedAtSeq = null;
    try {
      await installUpdate();
    } catch (error) {
      if (error instanceof UpdateInstallError && error.type === "active_work") {
        updates.refusedAtSeq = updates.seq;
      } else if (!(error instanceof UpdateInstallError && error.type === "install_failed")) {
        // A failed install reaches the window as `ready` with its error.
        console.warn("[switchboard] the update did not start", error);
      }
    } finally {
      updates.installRequested = false;
    }
  }

  function onclick(): void {
    if (updates.state?.type === "reinstall_needed") {
      onOpenSettings();
      return;
    }
    void install();
  }
</script>

{#if view !== null}
  <UpdateButton
    look={view.look}
    disabled={view.disabled}
    label={copy.label}
    tooltip={view.tooltip}
    {testid}
    {onclick}
    class={className}
  />
{/if}
