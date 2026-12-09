// The app's update state, as the backend reports it. The `get_update_state`
// reply and the `update_state_changed` events can arrive in either order, so
// the store keeps whichever has the higher `seq`.

import {
  getUpdateState,
  installUpdate,
  listenUpdateStateChanged,
  UpdateInstallError,
} from "$lib/api";
import { anyProjectBusy } from "$lib/state/workspace.svelte";
import type { UpdateEvent, UpdateState } from "$lib/types";

type Updates = {
  /// Null until the first reply or event arrives.
  state: UpdateState | null;
  seq: number;
  runningVersion: string | null;
  /// The `seq` at which the backend last refused an install for active work.
  /// The refusal is shown until the state changes or the next install request.
  refusedAtSeq: number | null;
  /// An `install_update` call is in flight.
  installRequested: boolean;
};

export const updates = $state<Updates>({
  state: null,
  seq: 0,
  runningVersion: null,
  refusedAtSeq: null,
  installRequested: false,
});

function apply(event: UpdateEvent): void {
  if (updates.state !== null && event.seq <= updates.seq) return;
  updates.state = event.state;
  updates.seq = event.seq;
}

/// Listen for changes, then read the current state. Listening first means no
/// change is missed between the read and the subscription. Returns the
/// unsubscribe function.
export async function startUpdates(): Promise<() => void> {
  const unlisten = await listenUpdateStateChanged(apply);
  try {
    const snapshot = await getUpdateState();
    updates.runningVersion = snapshot.running_version;
    apply(snapshot);
  } catch (err) {
    console.warn("[switchboard] could not read the update state", err);
  }
  return unlisten;
}

/// Why the held update is waiting for an agent or workflow to end, or null if
/// it is not. `running` means the window sees work running, which disables
/// the Update button. `refused` means the backend refused the last install for
/// work the window does not see, which leaves the button enabled, because that
/// work can end without any event that would enable it again.
export function waitingForWork(): "running" | "refused" | null {
  if (updates.state?.type !== "ready" || updates.installRequested) return null;
  if (anyProjectBusy.value) return "running";
  if (updates.refusedAtSeq === updates.seq) return "refused";
  return null;
}

/// Ask the backend to install the held update. On success the app restarts,
/// so the call may never return.
export async function requestInstall(): Promise<void> {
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

export const _testing = {
  reset(): void {
    updates.state = null;
    updates.seq = 0;
    updates.runningVersion = null;
    updates.refusedAtSeq = null;
    updates.installRequested = false;
  },
};
