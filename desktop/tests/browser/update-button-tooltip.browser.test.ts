import { tick } from "svelte";
import { expect, test, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-svelte";
import UpdateButtonHost from "./UpdateButtonHost.svelte";

// Real WebKit, because bits-ui closes a tooltip on a press only when the press
// lands outside the tooltip's measured box, and jsdom measures every box as
// zero.
test.each([
  { disabled: true, calls: 0 },
  { disabled: false, calls: 1 },
])("a click keeps the Update tooltip open (disabled: $disabled)", async ({ disabled, calls }) => {
  const onclick = vi.fn();
  render(UpdateButtonHost, { props: { disabled, onclick } });
  const button = page.getByTestId("update-button");

  // Without a press elsewhere first, the first test in this file kept its
  // tooltip open even when the tooltip closed on a click.
  await page.getByTestId("update-parking").click();
  await button.hover();
  await expect.element(page.getByTestId("tooltip-content")).toBeVisible();

  vi.useFakeTimers();
  try {
    // Playwright refuses to click an `aria-disabled` element; a person can.
    await button.click({ force: true });
    await vi.advanceTimersByTimeAsync(200);
    await tick();
    expect(document.querySelector('[data-testid="tooltip-content"]')).not.toBeNull();
  } finally {
    vi.useRealTimers();
  }
  expect(onclick).toHaveBeenCalledTimes(calls);
});
