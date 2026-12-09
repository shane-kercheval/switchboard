import { beforeEach, describe, expect, it, vi } from "vitest";
import { startUpdates, updates, _testing as updatesTesting } from "./updates.svelte";
import type { UpdateEvent, UpdateSnapshot } from "$lib/types";

const calls: string[] = [];
let reply: (snapshot: UpdateSnapshot) => void = () => {};
let emit: (event: UpdateEvent) => void = () => {};

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (cmd: string) => {
    calls.push(cmd);
    return await new Promise((resolve) => (reply = resolve));
  },
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (event: string, handler: (event: { payload: UpdateEvent }) => void) => {
    calls.push(`listen ${event}`);
    emit = (payload) => handler({ payload });
    return () => {};
  },
}));

beforeEach(() => {
  updatesTesting.reset();
  calls.length = 0;
});

/// Start the store and wait until it has asked for the state. The start's
/// promise is wrapped, because an async function would wait for it.
async function started(): Promise<{ done: Promise<() => void> }> {
  const done = startUpdates();
  await vi.waitFor(() => expect(calls).toContain("get_update_state"));
  return { done };
}

describe("updates store", () => {
  it("listens for changes before it reads the state", async () => {
    const { done } = await started();
    reply({ seq: 0, state: { type: "unavailable" }, running_version: "1.0.0" });
    await done;

    expect(calls).toEqual(["listen update_state_changed", "get_update_state"]);
    expect(updates.state).toEqual({ type: "unavailable" });
    expect(updates.runningVersion).toBe("1.0.0");
  });

  it("keeps an event that is newer than the reply that arrives after it", async () => {
    const { done } = await started();
    emit({ seq: 3, state: { type: "ready", version: "1.2.0", install_error: null } });
    reply({ seq: 2, state: { type: "checking" }, running_version: "1.0.0" });
    await done;

    expect(updates.state).toEqual({ type: "ready", version: "1.2.0", install_error: null });
    expect(updates.seq).toBe(3);
    expect(updates.runningVersion).toBe("1.0.0");
  });

  it("takes a reply that is newer than an event that arrived before it", async () => {
    const { done } = await started();
    emit({ seq: 1, state: { type: "checking" } });
    reply({ seq: 2, state: { type: "idle", last_checked: null }, running_version: "1.0.0" });
    await done;

    expect(updates.state).toEqual({ type: "idle", last_checked: null });
  });

  it("ignores an event older than the state it holds", async () => {
    const { done } = await started();
    reply({ seq: 5, state: { type: "idle", last_checked: null }, running_version: "1.0.0" });
    await done;

    emit({ seq: 4, state: { type: "checking" } });

    expect(updates.state).toEqual({ type: "idle", last_checked: null });
  });
});
