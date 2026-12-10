import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  requestInstall,
  startUpdates,
  updates,
  waitingForWork,
  _testing as updatesTesting,
} from "./updates.svelte";
import { anyProjectBusy } from "$lib/state/workspace.svelte";
import type { UpdateEvent, UpdateSnapshot, UpdateState } from "$lib/types";

const READY: UpdateState = { type: "ready", version: "1.2.0", install_error: null };

const calls: string[] = [];
let reply: (snapshot: UpdateSnapshot) => void = () => {};
let fail: (error: unknown) => void = () => {};
let emit: (event: UpdateEvent) => void = () => {};
let install: () => Promise<unknown> = async () => null;

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (cmd: string) => {
    calls.push(cmd);
    if (cmd === "install_update") return await install();
    return await new Promise((resolve, reject) => {
      reply = resolve;
      fail = reject;
    });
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
  anyProjectBusy.value = false;
  install = async () => null;
  calls.length = 0;
});

afterEach(() => {
  anyProjectBusy.value = false;
  vi.restoreAllMocks();
});

/// Start the store and wait until it has asked for the state. The start's
/// promise is wrapped, because an async function would wait for it.
async function started(): Promise<{ done: Promise<() => void> }> {
  const done = startUpdates();
  await vi.waitFor(() => expect(calls).toContain("get_update_state"));
  return { done };
}

/// Start the store holding `state` at `seq`.
async function holding(state: UpdateState, seq: number): Promise<void> {
  const { done } = await started();
  reply({ seq, state, running_version: "1.0.0" });
  await done;
}

function refuse(type: string): () => Promise<never> {
  return async () => {
    throw { type, message: "refused" };
  };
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

  it("applies events after the state could not be read", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const { done } = await started();
    fail(new Error("ipc failed"));
    await done;

    emit({ seq: 1, state: READY });

    expect(updates.state).toEqual(READY);
  });
});

describe("requestInstall", () => {
  it("marks the install as requested until the call ends", async () => {
    await holding(READY, 4);
    let finish: () => void = () => {};
    install = () => new Promise<void>((resolve) => (finish = resolve));

    const request = requestInstall();
    expect(updates.installRequested).toBe(true);

    finish();
    await request;
    expect(updates.installRequested).toBe(false);
  });

  it("records an active-work refusal at the current seq", async () => {
    await holding(READY, 4);
    install = refuse("active_work");

    await requestInstall();

    expect(updates.refusedAtSeq).toBe(4);
    expect(waitingForWork()).toBe("refused");
  });

  it("clears the last refusal before it asks again", async () => {
    await holding(READY, 4);
    install = refuse("active_work");
    await requestInstall();
    let refusalDuringCall: number | null = -1;
    install = () => {
      refusalDuringCall = updates.refusedAtSeq;
      return new Promise(() => {});
    };

    void requestInstall();
    await vi.waitFor(() => expect(refusalDuringCall).not.toBe(-1));

    expect(refusalDuringCall).toBeNull();
  });

  it.each(["install_failed", "not_ready", "something_new"])(
    "leaves no refusal after a %s error",
    async (type) => {
      vi.spyOn(console, "warn").mockImplementation(() => {});
      await holding(READY, 4);
      install = refuse("active_work");
      await requestInstall();
      install = refuse(type);

      await requestInstall();

      expect(updates.refusedAtSeq).toBeNull();
      expect(waitingForWork()).toBeNull();
    },
  );

  it("waits for work the window sees running, except while an install is requested", async () => {
    await holding(READY, 4);
    expect(waitingForWork()).toBeNull();

    anyProjectBusy.value = true;
    expect(waitingForWork()).toBe("running");

    install = () => new Promise(() => {});
    void requestInstall();
    expect(waitingForWork()).toBeNull();
  });

  it("does not wait for work when no update is held", async () => {
    await holding({ type: "idle", last_checked: null }, 4);
    anyProjectBusy.value = true;

    expect(waitingForWork()).toBeNull();
  });
});
