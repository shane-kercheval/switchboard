import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-svelte";
import App from "../../src/App.svelte";
import { PROJECT_ID } from "./fixtures";

const CREATED_AT = "2026-05-16T00:00:00Z";

vi.mock("@tauri-apps/api/core", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@tauri-apps/api/core")>()),
  invoke: async (command: string): Promise<unknown> => {
    const project = {
      id: PROJECT_ID,
      name: "empty-project",
      directory: "/fixture/empty",
      directory_available: true,
      created_at: CREATED_AT,
      last_activity: CREATED_AT,
      archived: false,
      archive_revision: 0,
    };
    switch (command) {
      case "workspace_status":
        return { persistable: true };
      case "list_projects":
        return [project];
      case "archived_project_activity":
        return { busy_agents: [], run_id: null };
      case "open_project":
        return project;
      case "load_project_conversation":
        return { items: [], agents: [] };
      case "get_harness_install_status":
        return { installed: true, version: "1.0.0", path_source: "login_shell" };
      case "get_update_state":
        return { seq: 1, state: { type: "idle" }, running_version: "1.0.0" };
      case "list_agents":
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

/// Whether the whole element is on screen with nothing drawn over it.
function inView(element: Element): boolean {
  const box = element.getBoundingClientRect();
  return [box.top + 2, box.bottom - 2].every((y) => {
    const hit = document.elementFromPoint(box.left + box.width / 2, y);
    return hit !== null && element.contains(hit);
  });
}

/// The mount point the app has in its window, which the stylesheet makes as tall
/// as the window. Without it the page grows and nothing in it scrolls.
let mountPoint: HTMLElement;
beforeEach(() => {
  mountPoint = document.createElement("div");
  mountPoint.id = "app";
  document.body.append(mountPoint);
});
afterEach(() => mountPoint.remove());

/// The form is taller than the default window. Centering one that cannot grow
/// puts its top above the scroll area, where no scrolling reaches it.
test("the page for a project with no agents scrolls from its heading to its button", async () => {
  await page.viewport(1100, 720);
  render(App, { target: mountPoint });
  await page.getByTestId("project-select").click();
  await expect.element(page.getByTestId("create-selection-compaction-limit")).toBeInTheDocument();
  expect(mountPoint.clientHeight).toBe(window.innerHeight);

  const heading = page.getByRole("heading", { name: "Create an agent" }).element();
  const submit = page.getByTestId("confirm-create-agent").element();
  await expect.poll(() => inView(heading)).toBe(true);
  expect(inView(submit)).toBe(false);

  submit.scrollIntoView({ block: "end" });
  await expect.poll(() => inView(submit)).toBe(true);
});
