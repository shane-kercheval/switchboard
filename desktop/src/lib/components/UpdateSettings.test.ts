import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import UpdateSettings from "./UpdateSettings.svelte";
import { startUpdates, _testing as updatesTesting } from "$lib/state/updates.svelte";
import { anyProjectBusy } from "$lib/state/workspace.svelte";
import { UPDATE_COPY, UPDATE_LINKS } from "$lib/updateCopy";
import type { UpdateState } from "$lib/types";

const invokeMock = vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => invokeMock(cmd, args),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async () => () => {},
}));

/// Answer `get_update_state` with `state`, and `install_update` with
/// `install`'s outcome.
async function mount(
  state: UpdateState,
  install: () => Promise<unknown> = async () => null,
): Promise<void> {
  invokeMock.mockImplementation(async (cmd) => {
    switch (cmd) {
      case "get_update_state":
        return { seq: 1, state, running_version: "1.0.0" };
      case "install_update":
        return await install();
      case "check_for_update":
      case "open_external_url":
        return null;
      default:
        throw new Error(`unexpected command ${cmd}`);
    }
  });
  await startUpdates();
  render(UpdateSettings);
}

function row(): HTMLElement {
  return screen.getByTestId("update-settings");
}

function calls(cmd: string): unknown[] {
  return invokeMock.mock.calls.filter(([name]) => name === cmd).map(([, args]) => args);
}

beforeEach(() => {
  updatesTesting.reset();
  anyProjectBusy.value = false;
  invokeMock.mockReset();
});

afterEach(() => {
  anyProjectBusy.value = false;
});

describe("UpdateSettings", () => {
  it("renders nothing until the state is known", () => {
    render(UpdateSettings);
    expect(screen.queryByTestId("update-settings")).toBeNull();
  });

  it.each<[UpdateState, { check: boolean; whatsNew: boolean; update: boolean }]>([
    [
      { type: "idle", last_checked: null },
      { check: true, whatsNew: true, update: false },
    ],
    [
      { type: "idle", last_checked: "2026-12-09T12:00:00Z" },
      { check: true, whatsNew: true, update: false },
    ],
    [{ type: "checking" }, { check: true, whatsNew: true, update: false }],
    [
      { type: "downloading", version: "1.2.0" },
      { check: true, whatsNew: true, update: false },
    ],
    [
      { type: "failed", stage: "check", message: "offline" },
      { check: true, whatsNew: true, update: false },
    ],
    [
      { type: "ready", version: "1.2.0", install_error: null },
      { check: false, whatsNew: true, update: true },
    ],
    [
      { type: "installing", version: "1.2.0" },
      { check: false, whatsNew: true, update: true },
    ],
    [
      { type: "reinstall_needed", message: "moved" },
      { check: false, whatsNew: false, update: false },
    ],
    [{ type: "unavailable" }, { check: false, whatsNew: true, update: false }],
  ])("renders %o with its actions", async (state, expected) => {
    await mount(state);

    expect(row()).toHaveAttribute("data-state", state.type);
    expect(screen.getByTestId("update-running-version")).toHaveTextContent(
      UPDATE_COPY.settings.runningVersion("1.0.0"),
    );
    expect(screen.queryByTestId("update-check") !== null).toBe(expected.check);
    expect(screen.queryByTestId("update-whats-new") !== null).toBe(expected.whatsNew);
    expect(screen.queryByTestId("update-settings-button") !== null).toBe(expected.update);
  });

  it("says a source build updates by pulling and building", async () => {
    await mount({ type: "unavailable" });

    expect(screen.getByTestId("update-status")).toHaveTextContent(
      UPDATE_COPY.settings.builtFromSource,
    );
  });

  it("invokes check_for_update from its button", async () => {
    await mount({ type: "idle", last_checked: null });

    await fireEvent.click(screen.getByTestId("update-check"));

    await waitFor(() => expect(calls("check_for_update")).toHaveLength(1));
  });

  it.each<UpdateState>([{ type: "checking" }, { type: "downloading", version: "1.2.0" }])(
    "disables its button in $type",
    async (state) => {
      await mount(state);
      expect(screen.getByTestId("update-check")).toBeDisabled();
    },
  );

  it("says the update waits while a project is busy, and not once all are idle", async () => {
    await mount({ type: "ready", version: "1.2.0", install_error: null });
    expect(screen.queryByTestId("update-waiting-for-work")).toBeNull();

    anyProjectBusy.value = true;
    await tick();
    expect(screen.getByTestId("update-waiting-for-work")).toHaveTextContent(
      UPDATE_COPY.settings.waitingForWork,
    );

    anyProjectBusy.value = false;
    await tick();
    expect(screen.queryByTestId("update-waiting-for-work")).toBeNull();
  });

  it("says the update waits after the backend refuses it for active work", async () => {
    await mount({ type: "ready", version: "1.2.0", install_error: null }, async () => {
      throw { type: "active_work", message: "busy" };
    });

    await fireEvent.click(screen.getByTestId("update-settings-button"));

    await waitFor(() =>
      expect(screen.getByTestId("update-waiting-for-work")).toHaveTextContent(
        UPDATE_COPY.settings.waitingForWork,
      ),
    );
  });

  it.each<[UpdateState, string]>([
    [{ type: "failed", stage: "check", message: "offline" }, UPDATE_COPY.settings.checkFailed],
    [
      { type: "failed", stage: "download", message: "offline" },
      UPDATE_COPY.settings.downloadFailed,
    ],
  ])("says which stage failed, with the error", async (state, text) => {
    await mount(state);

    expect(screen.getByTestId("update-failure")).toHaveTextContent(text);
    expect(screen.getByTestId("update-failure-detail")).toHaveTextContent("offline");
  });

  it("gives a failed install's likely causes and its error", async () => {
    await mount({ type: "ready", version: "1.2.0", install_error: "Permission denied." });

    expect(screen.getByTestId("update-install-failure")).toHaveTextContent(
      UPDATE_COPY.settings.installFailedCauses,
    );
    expect(screen.getByTestId("update-failure-detail")).toHaveTextContent("Permission denied.");
  });

  it("tells a user whose install could not be restored to download Switchboard again", async () => {
    await mount({ type: "reinstall_needed", message: "The previous app is in /tmp/old." });

    expect(screen.getByTestId("update-reinstall-needed")).toHaveTextContent(
      UPDATE_COPY.settings.reinstallNeeded,
    );
    expect(screen.getByTestId("update-failure-detail")).toHaveTextContent(
      "The previous app is in /tmp/old.",
    );
    await fireEvent.click(screen.getByTestId("update-download-latest"));
    await waitFor(() => expect(calls("open_external_url")).toEqual([{ url: UPDATE_LINKS.latest }]));
  });

  it.each<UpdateState>([
    { type: "idle", last_checked: "2026-12-09T12:00:00Z" },
    { type: "failed", stage: "download", message: "offline" },
    { type: "unavailable" },
  ])("links What's new to the newest release's page in $type", async (state) => {
    await mount(state);

    await fireEvent.click(screen.getByTestId("update-whats-new"));

    await waitFor(() => expect(calls("open_external_url")).toEqual([{ url: UPDATE_LINKS.latest }]));
  });

  it("links What's new to the offered release's page", async () => {
    await mount({ type: "ready", version: "1.2.0", install_error: null });

    await fireEvent.click(screen.getByTestId("update-whats-new"));

    await waitFor(() =>
      expect(calls("open_external_url")).toEqual([{ url: UPDATE_LINKS.release("1.2.0") }]),
    );
  });
});
