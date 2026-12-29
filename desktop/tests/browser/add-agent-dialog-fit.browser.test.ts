import { beforeEach, expect, test, vi } from "vitest";
import { page, userEvent } from "vitest/browser";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => null),
  convertFileSrc: (path: string) => `asset://localhost/${path}`,
}));

import { render } from "vitest-browser-svelte";
import AddAgentModal from "$lib/components/AddAgentModal.svelte";
import { _testing as preferencesTesting } from "$lib/preferences.svelte";
import type { AgentRecord } from "$lib/types";
import { ALICE } from "./fixtures";

/// The size the app's window opens at.
const DEFAULT_WINDOW = [1100, 720] as const;

beforeEach(() => preferencesTesting.reset({ ready: true }));

async function openDialog(
  [width, height]: readonly [number, number],
  props: { error?: string; roster?: AgentRecord[] } = {},
): Promise<void> {
  await page.viewport(width, height);
  render(AddAgentModal, { open: true, onSubmit: vi.fn(), onCancel: vi.fn(), ...props });
  await expect.element(page.getByTestId("create-selection-compaction-limit")).toBeInTheDocument();
}

function element(testid: string): HTMLElement {
  return page.getByTestId(testid).element() as HTMLElement;
}

/// The part of the dialog that scrolls.
function scroller(): HTMLElement {
  return element("create-agent-fields");
}

/// Whether the element is on screen, with nothing drawn over it, at each of
/// these fractions of its height.
function visibleAt(testid: string, fractions: number[]): boolean {
  const target = element(testid);
  const box = target.getBoundingClientRect();
  return fractions.every((fraction) => {
    const hit = document.elementFromPoint(
      box.left + box.width / 2,
      box.top + box.height * fraction,
    );
    return hit !== null && target.contains(hit);
  });
}

function inView(testid: string): boolean {
  return visibleAt(testid, [0.1, 0.9]);
}

async function expectButtonsInView(): Promise<void> {
  await expect
    .poll(() => ({
      cancel: inView("cancel-create-agent"),
      submit: inView("confirm-create-agent"),
    }))
    .toEqual({ cancel: true, submit: true });
  // One scrollbar: the dialog's own body, outside the fields, has nothing to scroll.
  const body = element("create-agent-form-embedded").parentElement as HTMLElement;
  expect(body.scrollHeight).toBe(body.clientHeight);
}

test("the buttons stay in view at the default window size while the form scrolls", async () => {
  await openDialog(DEFAULT_WINDOW);

  await expectButtonsInView();
  expect(scroller().scrollHeight).toBeGreaterThan(scroller().clientHeight);
  expect(inView("agent-name")).toBe(false);
  const before = element("confirm-create-agent").getBoundingClientRect().top;

  scroller().scrollTop = scroller().scrollHeight;

  await expect.poll(() => inView("agent-name")).toBe(true);
  await expectButtonsInView();
  const moved = element("confirm-create-agent").getBoundingClientRect().top - before;
  expect(Math.abs(moved)).toBeLessThan(1);
});

// At these heights the name field opens below the visible fields, across their
// edge, or inside them. WebKit can leave a few pixels of a focused field cut
// off, so its middle is checked, where its text is.
test.each([720, 760, 800, 840])(
  "the name field can be read when reached with the keyboard in a window %ipx tall",
  async (height) => {
    await openDialog([1100, height]);
    // The dialog takes focus as it opens, which would undo a focus set earlier.
    await expect.poll(() => element("dialog-content").contains(document.activeElement)).toBe(true);
    element("create-selection-compaction-limit").focus();
    await userEvent.keyboard("{Tab}");

    await expect.poll(() => document.activeElement?.getAttribute("data-testid")).toBe("agent-name");
    await expect.poll(() => visibleAt("agent-name", [0.3, 0.5, 0.7])).toBe(true);
    await expectButtonsInView();
  },
);

test("a failed create's error is in view wherever the form is scrolled", async () => {
  await openDialog(DEFAULT_WINDOW, { error: "Couldn't create the agent." });

  expect(scroller().scrollTop).toBe(0);
  await expect.poll(() => inView("error")).toBe(true);
  await expectButtonsInView();
});

test("the button row says once why Create is disabled, wherever the form is scrolled", async () => {
  await openDialog(DEFAULT_WINDOW, { roster: [{ ...ALICE, name: "claude" }] });
  const message = page.getByTestId("agent-name-error");
  await expect.element(page.getByTestId("confirm-create-agent")).toBeDisabled();

  for (const scrollTop of [0, scroller().scrollHeight]) {
    scroller().scrollTop = scrollTop;
    await expect.poll(() => inView("agent-name-error")).toBe(true);
    expect(message.elements()).toHaveLength(1);
    await expectButtonsInView();
  }
  await expect
    .element(page.getByTestId("agent-name"))
    .toHaveAccessibleDescription("An agent named 'claude' already exists");

  await page.getByTestId("agent-name").fill("claude-2");
  await expect.element(page.getByTestId("confirm-create-agent")).toBeEnabled();
  await expect.element(message).not.toBeInTheDocument();
});

test("the buttons stay in view on the Attach existing tab, in a window too short for it too", async () => {
  await openDialog(DEFAULT_WINDOW);
  await page.getByTestId("mode-attach").click();
  await expect.element(page.getByTestId("attach-session-id")).toBeInTheDocument();
  await expectButtonsInView();
  expect(scroller().scrollHeight).toBe(scroller().clientHeight);
  expect(inView("attach-session-id")).toBe(true);

  await page.viewport(1100, 320);
  await expectButtonsInView();
  expect(scroller().scrollHeight).toBeGreaterThan(scroller().clientHeight);
  scroller().scrollTop = scroller().scrollHeight;
  await expect.poll(() => inView("attach-session-id")).toBe(true);
});
