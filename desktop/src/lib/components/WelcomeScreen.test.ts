import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { fireEvent, render, screen } from "@testing-library/svelte";
import WelcomeScreen from "./WelcomeScreen.svelte";
import { _testing as availabilityTesting } from "$lib/harnessAvailability.svelte";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => invokeMock(cmd, args),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: () => Promise.resolve(() => {}),
}));

beforeEach(() => {
  invokeMock.mockReset();
  // The embedded "Supported CLIs" row probes each harness on mount.
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "get_harness_install_status") {
      return { installed: true, version: "1.0.0", path_source: "login_shell" };
    }
    if (cmd.startsWith("check_") && cmd.endsWith("_auth")) return null;
    throw new Error(`unexpected invoke: ${cmd}`);
  });
  availabilityTesting.reset();
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("WelcomeScreen", () => {
  it("the MCP setup button calls onOpenMcpSettings and not onAddProject", async () => {
    const onAddProject = vi.fn<() => void>();
    const onOpenMcpSettings = vi.fn<() => void>();
    render(WelcomeScreen, { props: { onAddProject, onOpenMcpSettings } });

    await fireEvent.click(screen.getByTestId("welcome-mcp-settings"));

    expect(onOpenMcpSettings).toHaveBeenCalledTimes(1);
    expect(onAddProject).not.toHaveBeenCalled();
  });

  it("the Add project button calls onAddProject and not onOpenMcpSettings", async () => {
    const onAddProject = vi.fn<() => void>();
    const onOpenMcpSettings = vi.fn<() => void>();
    render(WelcomeScreen, { props: { onAddProject, onOpenMcpSettings } });

    await fireEvent.click(screen.getByTestId("welcome-add-project"));

    expect(onAddProject).toHaveBeenCalledTimes(1);
    expect(onOpenMcpSettings).not.toHaveBeenCalled();
  });
});
