import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import UpdateControl from "./UpdateControl.svelte";
import { startUpdates, _testing as updatesTesting } from "$lib/state/updates.svelte";
import { anyProjectBusy } from "$lib/state/workspace.svelte";
import { UPDATE_COPY } from "$lib/updateCopy";
import type { UpdateEvent, UpdateSnapshot, UpdateState } from "$lib/types";

const invokeMock = vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => invokeMock(cmd, args),
}));

let emitUpdate: ((event: UpdateEvent) => void) | null = null;
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (event: string, handler: (event: { payload: unknown }) => void) => {
    if (event === "update_state_changed") {
      emitUpdate = (payload) => handler({ payload });
    }
    return () => {};
  },
}));

const READY: UpdateState = { type: "ready", version: "1.2.0", install_error: null };
/// The plugin's text for a failed move, which has no closing period.
const PLUGIN_ERROR = "Failed to move the new app into place";

function snapshot(seq: number, state: UpdateState): UpdateSnapshot {
  return { seq, state, running_version: "1.0.0" };
}

/// Answer `get_update_state` with `state`, and `install_update` with
/// `install`'s outcome.
function backend(state: UpdateState, install: () => Promise<unknown> = async () => null): void {
  invokeMock.mockImplementation(async (cmd) => {
    switch (cmd) {
      case "get_update_state":
        return snapshot(1, state);
      case "install_update":
        return await install();
      default:
        throw new Error(`unexpected command ${cmd}`);
    }
  });
}

async function mount(
  state: UpdateState,
  install?: () => Promise<unknown>,
): Promise<{
  onOpenSettings: ReturnType<typeof vi.fn>;
}> {
  backend(state, install);
  await startUpdates();
  const onOpenSettings = vi.fn();
  render(UpdateControl, { props: { onOpenSettings } });
  await tick();
  return { onOpenSettings };
}

function button(): HTMLElement {
  return screen.getByTestId("update-button");
}

async function hoverTooltip(trigger: HTMLElement): Promise<string> {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  try {
    await fireEvent.pointerEnter(trigger);
    await vi.advanceTimersByTimeAsync(1100);
    return (screen.getByTestId("tooltip-content").textContent ?? "").trim();
  } finally {
    vi.useRealTimers();
  }
}

function installCalls(): number {
  return invokeMock.mock.calls.filter(([cmd]) => cmd === "install_update").length;
}

beforeEach(() => {
  updatesTesting.reset();
  anyProjectBusy.value = false;
  emitUpdate = null;
  invokeMock.mockReset();
});

afterEach(() => {
  anyProjectBusy.value = false;
});

describe("UpdateControl", () => {
  it.each<UpdateState>([
    { type: "unavailable" },
    { type: "idle", last_checked: null },
    { type: "idle", last_checked: "2026-12-09T12:00:00Z" },
    { type: "checking" },
    { type: "downloading", version: "1.2.0" },
    { type: "failed", stage: "check", message: "offline" },
    { type: "failed", stage: "download", message: "offline" },
  ])("is absent in $type", async (state) => {
    await mount(state);
    expect(screen.queryByTestId("update-button")).toBeNull();
  });

  it("is absent for a state type it does not know", async () => {
    await mount({ type: "something_new" } as unknown as UpdateState);
    expect(screen.queryByTestId("update-button")).toBeNull();
  });

  it("appears when a ready event arrives", async () => {
    await mount({ type: "idle", last_checked: null });
    expect(screen.queryByTestId("update-button")).toBeNull();

    emitUpdate?.({ seq: 2, state: READY });
    await waitFor(() => expect(button()).toBeInTheDocument());
  });

  it("keeps a ready event that arrives before the state's reply", async () => {
    let reply: (value: UpdateSnapshot) => void = () => {};
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === "get_update_state") {
        return await new Promise<UpdateSnapshot>((resolve) => (reply = resolve));
      }
      throw new Error(`unexpected command ${cmd}`);
    });
    render(UpdateControl, { props: { onOpenSettings: vi.fn() } });
    const started = startUpdates();
    await waitFor(() => expect(emitUpdate).not.toBeNull());

    emitUpdate?.({ seq: 2, state: READY });
    await waitFor(() => expect(button()).toBeInTheDocument());
    reply(snapshot(1, { type: "downloading", version: "1.2.0" }));
    await started;
    await tick();

    expect(button()).toBeInTheDocument();
  });

  it("is enabled with the update text when no project is busy", async () => {
    await mount(READY);

    expect(button()).not.toHaveAttribute("aria-disabled");
    expect(await hoverTooltip(button())).toBe(UPDATE_COPY.button.ready("1.2.0"));
  });

  it("is disabled with the active-work text while a project is busy, and enabled once all are idle", async () => {
    await mount(READY);
    anyProjectBusy.value = true;
    await tick();

    expect(button()).toHaveAttribute("aria-disabled", "true");
    expect(await hoverTooltip(button())).toBe(UPDATE_COPY.button.activeWork("1.2.0"));
    await fireEvent.click(button());
    expect(installCalls()).toBe(0);

    anyProjectBusy.value = false;
    await tick();
    expect(button()).not.toHaveAttribute("aria-disabled");
  });

  it("invokes install_update on a click", async () => {
    await mount(READY, () => new Promise(() => {}));

    await fireEvent.click(button());

    expect(installCalls()).toBe(1);
  });

  it("shows the active-work text after the backend refuses, stays enabled, and asks again on the next click", async () => {
    await mount(READY, async () => {
      throw { type: "active_work", message: "busy" };
    });

    await fireEvent.click(button());
    await waitFor(() => expect(installCalls()).toBe(1));
    await tick();

    expect(button()).not.toHaveAttribute("aria-disabled");
    expect(await hoverTooltip(button())).toBe(UPDATE_COPY.button.activeWork("1.2.0"));

    await fireEvent.click(button());
    await waitFor(() => expect(installCalls()).toBe(2));
  });

  it("drops the refusal's text once the state changes", async () => {
    await mount(READY, async () => {
      throw { type: "active_work", message: "busy" };
    });
    await fireEvent.click(button());
    await waitFor(() => expect(installCalls()).toBe(1));

    emitUpdate?.({ seq: 2, state: { type: "ready", version: "1.3.0", install_error: null } });
    await tick();

    expect(await hoverTooltip(button())).toBe(UPDATE_COPY.button.ready("1.3.0"));
  });

  it("is busy and disabled while installing", async () => {
    await mount({ type: "installing", version: "1.2.0" });

    expect(button()).toHaveAttribute("aria-busy", "true");
    expect(button()).toHaveAttribute("aria-disabled", "true");
    await fireEvent.click(button());
    expect(installCalls()).toBe(0);
  });

  it("is busy and disabled while its install call is in flight", async () => {
    await mount(READY, () => new Promise(() => {}));

    await fireEvent.click(button());
    await tick();

    expect(button()).toHaveAttribute("aria-busy", "true");
    await fireEvent.click(button());
    expect(installCalls()).toBe(1);
  });

  it("shows a failed install's error on its own line and stays clickable", async () => {
    await mount({ type: "ready", version: "1.2.0", install_error: PLUGIN_ERROR });

    expect(button()).not.toHaveAttribute("aria-disabled");
    const tooltip = await hoverTooltip(button());
    expect(tooltip).toBe(UPDATE_COPY.button.installFailed(PLUGIN_ERROR));
    expect(tooltip.split("\n")).toEqual([PLUGIN_ERROR, expect.any(String)]);
    await fireEvent.click(button());
    expect(installCalls()).toBe(1);
  });

  it("shows a failed install that a click reports, and stays clickable", async () => {
    await mount(READY, async () => {
      emitUpdate?.({
        seq: 2,
        state: { type: "ready", version: "1.2.0", install_error: PLUGIN_ERROR },
      });
      throw { type: "install_failed", message: PLUGIN_ERROR };
    });

    await fireEvent.click(button());
    await waitFor(() => expect(installCalls()).toBe(1));
    await tick();

    expect(button()).not.toHaveAttribute("aria-disabled");
    const tooltip = await hoverTooltip(button());
    expect(tooltip).toBe(UPDATE_COPY.button.installFailed(PLUGIN_ERROR));
    expect(tooltip.split("\n")).toEqual([PLUGIN_ERROR, expect.any(String)]);
  });

  it("names the button by what it would do or why it cannot", async () => {
    await mount(READY);
    expect(button()).toHaveAccessibleName(UPDATE_COPY.button.ready("1.2.0"));

    anyProjectBusy.value = true;
    await tick();
    expect(button()).toHaveAccessibleName(UPDATE_COPY.button.activeWork("1.2.0"));

    emitUpdate?.({ seq: 2, state: { type: "reinstall_needed", message: "moved" } });
    await tick();
    expect(button()).toHaveAccessibleName(UPDATE_COPY.button.reinstallNeeded);
  });

  it("shows a refusal from one copy of the button in every copy", async () => {
    backend(READY, async () => {
      throw { type: "active_work", message: "busy" };
    });
    await startUpdates();
    render(UpdateControl, { props: { onOpenSettings: vi.fn(), testid: "first" } });
    render(UpdateControl, { props: { onOpenSettings: vi.fn(), testid: "second" } });
    await tick();

    await fireEvent.click(screen.getByTestId("first"));
    await waitFor(() => expect(installCalls()).toBe(1));
    await tick();

    expect(await hoverTooltip(screen.getByTestId("second"))).toBe(
      UPDATE_COPY.button.activeWork("1.2.0"),
    );
  });

  it("opens Settings on a click when the app needs a reinstall", async () => {
    const { onOpenSettings } = await mount({ type: "reinstall_needed", message: "moved" });

    expect(button()).toHaveAttribute("data-look", "error");
    await fireEvent.click(button());

    expect(onOpenSettings).toHaveBeenCalledOnce();
    expect(installCalls()).toBe(0);
  });
});
