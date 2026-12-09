// The app's update state, as the backend reports it. The `get_update_state`
// reply and the `update_state_changed` events can arrive in either order, so
// the store keeps whichever has the higher `seq`.

import { getUpdateState, listenUpdateStateChanged } from "$lib/api";
import type { UpdateEvent, UpdateState } from "$lib/types";

type Updates = {
  /// Null until the first reply or event arrives.
  state: UpdateState | null;
  seq: number;
  runningVersion: string | null;
  /// The `seq` at which the backend last refused an install for active work.
  /// The refusal is shown until the state changes, and never disables the
  /// button: work the window does not see can end without any event.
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

export const _testing = {
  reset(): void {
    updates.state = null;
    updates.seq = 0;
    updates.runningVersion = null;
    updates.refusedAtSeq = null;
    updates.installRequested = false;
  },
};
