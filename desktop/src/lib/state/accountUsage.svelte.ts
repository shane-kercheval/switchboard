import { invoke } from "@tauri-apps/api/core";
import type { AccountUsageHarness } from "$lib/harnessCapabilities";
import { observeUsage } from "$lib/state/harnessUsage.svelte";
import { codexAccountUsageView } from "$lib/usageWindows";

const COMMAND = {
  codex: "read_codex_account_usage",
  antigravity: "read_antigravity_account_usage",
} satisfies Record<AccountUsageHarness, string>;

// Simultaneous usage and turn starts led agy 1.5.25 to eagerly load all MCP tools in 3 of 20 measured rounds.
const ANTIGRAVITY_TURN_END_DELAY_MS = 2000;

type RefreshSlot = {
  inFlight: Promise<void> | null;
  pendingAt: number | null;
  timer: ReturnType<typeof setTimeout> | null;
};

function newSlot(): RefreshSlot {
  return { inFlight: null, pendingAt: null, timer: null };
}

const slots: Record<AccountUsageHarness, RefreshSlot> = {
  codex: newSlot(),
  antigravity: newSlot(),
};

/// Keep one follow-up because a read already in flight may predate the turn
/// that triggered the request. Nothing waits for it on the turn's path.
export function requestAccountUsageRefresh(
  harness: AccountUsageHarness,
  trigger: "panel_open" | "turn_end" = "panel_open",
): void {
  const slot = slots[harness];
  const now = performance.now();
  const delay =
    harness === "antigravity" && trigger === "turn_end" ? ANTIGRAVITY_TURN_END_DELAY_MS : 0;
  slot.pendingAt = Math.max(slot.pendingAt ?? now, now + delay);
  startPendingRead(harness, slot);
}

function startPendingRead(harness: AccountUsageHarness, slot: RefreshSlot): void {
  if (slot.inFlight !== null || slot.pendingAt === null) return;

  if (slot.timer !== null) clearTimeout(slot.timer);
  slot.timer = null;
  const waitMs = slot.pendingAt - performance.now();
  if (waitMs > 0) {
    slot.timer = setTimeout(() => startPendingRead(harness, slot), Math.ceil(waitMs));
    return;
  }

  slot.pendingAt = null;
  slot.inFlight = readOnce(harness)
    .catch((e: unknown) => console.warn(`${harness} account usage read failed`, e))
    .finally(() => {
      slot.inFlight = null;
      startPendingRead(harness, slot);
    });
}

/// A missing reading leaves the last payload and its measurement time intact.
async function readOnce(harness: AccountUsageHarness): Promise<void> {
  let usage: unknown;
  try {
    usage = await invoke(COMMAND[harness]);
  } catch (e) {
    console.warn(`could not read ${harness} account usage`, e);
    return;
  }
  if (usage === null || usage === undefined) return;
  if (harness === "codex") reportDiagnostics(usage);
  observeUsage(harness, {
    payload: usage,
    observed_at: new Date().toISOString(),
  });
}

/// Conditions last reported, so a standing one logs once.
let lastDiagnostics = "";

/// Log what the reading could not be read as, once per distinct condition.
///
/// **Here rather than in the reader**, which is pure and runs inside a
/// `$derived`: a warning there would re-fire on every recompute. Deduplicated
/// the way the backend's failure log is, because the conditions worth reporting
/// are steady states — a field the server stopped emitting stays absent on every
/// refresh — and an unsuppressed line would bury the transient ones.
///
/// **An empty reading is not itself a condition.** An account whose only quota
/// is a model reserve legitimately renders nothing, and so does one whose
/// windows have all cycled. Only a structural failure to read a bucket is
/// reported, which is what separates "nothing to show" from "we could not tell".
function reportDiagnostics(usage: unknown): void {
  // `nowMs` is passed but cannot matter: see the invariant on
  // `CodexAccountDiagnostic`. A test pins it.
  const { diagnostics } = codexAccountUsageView(usage, Date.now());
  const summary = diagnostics
    .map((d) => ("slot" in d ? `${d.kind}:${d.limitId}.${d.slot}` : `${d.kind}:${d.limitId}`))
    .sort()
    .join(",");
  if (summary === lastDiagnostics) return;
  const cleared = summary === "" && lastDiagnostics !== "";
  lastDiagnostics = summary;
  if (summary !== "") {
    console.warn(`codex account usage: unreadable response (${summary})`);
  } else if (cleared) {
    // The other half of the story, and otherwise invisible: without it the log
    // shows a condition that appears never to have ended. Matches the backend's
    // failure log, which logs its recovery for the same reason.
    console.info("codex account usage: response is readable again");
  }
}

export const _testing = {
  /// A test with a delayed request must advance its clock to make it eligible.
  async settled(): Promise<void> {
    await Promise.all(
      Object.values(slots).map(async (slot) => {
        while (slot.inFlight !== null) await slot.inFlight;
      }),
    );
  },
  reset(): void {
    for (const harness of Object.keys(COMMAND) as AccountUsageHarness[]) {
      const slot = slots[harness];
      if (slot.timer !== null) clearTimeout(slot.timer);
      slot.pendingAt = null;
      slots[harness] = newSlot();
    }
    lastDiagnostics = "";
  },
};
