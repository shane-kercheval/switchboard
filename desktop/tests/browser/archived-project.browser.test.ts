import { expect, test, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-svelte";
import App from "../../src/App.svelte";
import { ALICE, PROJECT_ID } from "./fixtures";

const backend = vi.hoisted(() => ({
  archived: true,
  updates: [] as unknown[],
  work: [] as string[],
}));

vi.mock("@tauri-apps/api/core", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@tauri-apps/api/core")>()),
  invoke: async (command: string, args?: Record<string, unknown>): Promise<unknown> => {
    const project = {
      id: PROJECT_ID,
      name: "archive-fixture",
      directory: "/fixture/archive",
      directory_available: true,
      created_at: ALICE.created_at,
      last_activity: ALICE.created_at,
      archived: backend.archived,
      archive_revision: backend.updates.length,
    };
    switch (command) {
      case "set_project_archived":
        backend.updates.push(args);
        backend.archived = args?.archived === true;
        return null;
      case "send_message":
      case "create_agent":
      case "fork_and_send":
      case "invoke_workflow":
        backend.work.push(command);
        return null;
      case "workspace_status":
        return { persistable: true };
      case "list_projects":
        return [project];
      case "archived_project_activity":
        return { busy_agents: [], run_id: null };
      case "open_project":
        return project;
      case "list_agents":
        return [ALICE];
      case "load_project_conversation":
        return { items: [], agents: [] };
      case "get_harness_install_status":
        return { installed: true, version: "1.0.0", path_source: "login_shell" };
      case "get_update_state":
        return { seq: 1, state: { type: "idle" }, running_version: "1.0.0" };
      case "list_workflow_runs":
      case "list_workflows":
      case "list_prompts":
      case "get_harness_usage":
      case "list_message_pins":
      case "desktop_pending_syncs":
      case "existing_attachment_paths":
        return [];
      default:
        return null;
    }
  },
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ startDragging: vi.fn(async () => undefined) }),
}));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: vi.fn(async () => vi.fn()) }),
}));

test("unarchiving replaces the archived panel with the composer without starting work", async (): Promise<void> => {
  await page.viewport(1100, 700);
  render(App);
  await page.getByTestId("project-view-archived").click();
  await page.getByTestId("project-select").click();

  const panel = page.getByTestId("archived-project-panel");
  await expect.element(panel).toBeVisible();
  await expect.element(page.getByTestId("compose-textarea")).not.toBeInTheDocument();
  await panel.getByRole("button", { name: "Unarchive", exact: true }).click();

  await expect.element(page.getByTestId("compose-textarea")).toBeVisible();
  await expect.element(panel).not.toBeInTheDocument();
  expect(backend.updates).toEqual([{ projectId: PROJECT_ID, archived: false }]);
  expect(backend.work).toEqual([]);
});
