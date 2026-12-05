import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { describe, expect, it } from "vitest";
import {
  claudeRateLimitView,
  claudeStoredWindows,
  antigravityAccountWindows,
  codexAccountUsageView,
  type StoredUsageWindow,
} from "./usageWindows";

/// Input validation against each harness's opaque payload. These live here
/// rather than in the Sidebar suite because they are about what the derivation
/// *accepts*, which a rendered card can only show as an absent meter — the
/// rendering claims (meter counts, labels, order, tone, fallback) stay at the
/// component level where they can actually be seen.
const NOW = Date.UTC(2026, 8, 17, 12, 0, 0);
const future = (seconds: number): number => Math.floor(NOW / 1000) + seconds;

/// A reading taken the way the app takes one: lifted into stored windows, then
/// rendered from them.
///
/// **Both halves, because neither is the reader on its own.** The tone and label
/// rules read a window's *delivering* context, so asserting them against a
/// hand-built store would let the extraction stop recording that context without
/// a single test noticing. Tests that need a store assembled from several readings
/// build one explicitly; everything about reading one payload goes through here.
function claudeView(
  payload: unknown,
  nowMs: number,
  model: string | undefined,
  observedAt?: string,
): ReturnType<typeof claudeRateLimitView> {
  return claudeRateLimitView(payload, claudeStoredWindows(payload, { model, observedAt }), nowMs);
}

function claudeWindows(fiveHour: unknown): ReturnType<typeof claudeRateLimitView> {
  return claudeView(
    {
      status: "allowed",
      unifiedWindows: {
        five_hour: fiveHour,
        seven_day: { utilization: 0.27, resetsAt: future(5 * 86400) },
      },
    },
    NOW,
    undefined,
  );
}

describe("claudeRateLimitView input validation", () => {
  it.each([
    ["a string utilization", { utilization: "0.5", resetsAt: future(3600) }],
    ["a utilization above 1", { utilization: 1.5, resetsAt: future(3600) }],
    ["a negative utilization", { utilization: -0.2, resetsAt: future(3600) }],
    ["no utilization", { resetsAt: future(3600) }],
    ["no reset", { utilization: 0.33 }],
    ["a string reset", { utilization: 0.33, resetsAt: "soon" }],
    ["a non-object entry", "five_hour"],
    ["a null entry", null],
  ])("drops a window with %s and keeps its sibling", (_case, fiveHour) => {
    // An unreadable window is not a nearly-empty one: a meter drawn from it
    // would state a number the harness never sent.
    const view = claudeWindows(fiveHour);
    expect(view?.windows.map((w) => w.key)).toEqual(["seven_day"]);
  });

  it("keeps a window whose fraction sits exactly on either bound", () => {
    // 0 and 1 are real readings — an empty window and a spent one.
    expect(
      claudeWindows({ utilization: 0, resetsAt: future(3600) })?.windows[0]?.usedFraction,
    ).toBe(0);
    expect(
      claudeWindows({ utilization: 1, resetsAt: future(3600) })?.windows[0]?.usedFraction,
    ).toBe(1);
  });

  it.each([
    ["a non-object payload", "nope"],
    ["null", null],
    ["a payload with nothing displayable", { status: "allowed" }],
  ])("returns null for %s", (_case, payload) => {
    expect(claudeView(payload, NOW, undefined)).toBeNull();
  });

  it("reads the container as absent when it is empty, so the fallback applies", () => {
    const view = claudeView(
      { status: "allowed", rateLimitType: "five_hour", resetsAt: future(3600), unifiedWindows: {} },
      NOW,
      undefined,
    );
    expect(view?.windows).toEqual([]);
    expect(view?.fallback?.label).toBe("5-hour limit");
  });
});

describe("claudeStoredWindows", () => {
  it("carries no window map for a payload with no window container", () => {
    // What makes the store's merge-versus-replace rule follow the data instead of
    // a harness name: a reading with nothing to merge says so by shape.
    expect(claudeStoredWindows({ status: "allowed" }, {})).toBeUndefined();
    expect(claudeStoredWindows({ unifiedWindows: {} }, {})).toBeUndefined();
    expect(claudeStoredWindows({ rateLimitsByLimitId: { codex: {} } }, {})).toBeUndefined();
  });

  it("records only windows this reader can name", () => {
    // Iterating the key list rather than the payload's keys is what keeps an
    // unlabelable window out of the store as well as off the card.
    const stored = claudeStoredWindows(
      {
        unifiedWindows: {
          five_hour: { utilization: 0.1, resetsAt: future(3600) },
          seven_day_omelette: { utilization: 0.9, resetsAt: future(3600) },
        },
      },
      {},
    );
    expect(Object.keys(stored ?? {})).toEqual(["five_hour"]);
  });

  it("stores a window whose fields are unreadable, leaving the judgement to render", () => {
    // Validating at ingest would freeze today's read into `usage.yaml`; storing
    // verbatim is what lets a later correction apply to windows already on disk.
    const stored = claudeStoredWindows(
      { unifiedWindows: { five_hour: { utilization: "later" } } },
      {},
    );
    expect(stored?.five_hour?.window).toEqual({ utilization: "later" });
    expect(claudeRateLimitView({ unifiedWindows: {} }, stored, NOW)).toBeNull();
  });

  it("tags every window with the same delivering context", () => {
    const stored = claudeStoredWindows(
      {
        status: "allowed_warning",
        rateLimitType: "seven_day",
        surpassedThreshold: 80,
        isUsingOverage: false,
        unifiedWindows: {
          five_hour: { utilization: 0.1, resetsAt: future(3600) },
          seven_day: { utilization: 0.81, resetsAt: future(5 * 86400) },
        },
      },
      { observedAt: "2026-09-17T11:00:00.000Z", model: "claude-opus-5", turnId: "turn-1" },
    );
    expect(stored?.five_hour).toMatchObject({
      status: "allowed_warning",
      rate_limit_type: "seven_day",
      surpassed_threshold: 80,
      is_using_overage: false,
      observed_at: "2026-09-17T11:00:00.000Z",
      model: "claude-opus-5",
      turn_id: "turn-1",
    });
  });
});

/// Two readings from the same account, a day apart, on different models — the
/// state this milestone exists for.
describe("claudeRateLimitView over a retained window set", () => {
  const OPUS_AT = "2026-09-17T11:59:00.000Z";
  const FABLE_AT = "2026-09-16T08:00:00.000Z";

  /// Complete about the windows this turn's model touched, silent about the
  /// model-gated cap it never did. Verified on the real account: two installs,
  /// same login, same moment, and only the Fable one carries the gated key.
  const opusTurn = {
    status: "allowed",
    isUsingOverage: false,
    unifiedWindows: {
      five_hour: { utilization: 0.07, resetsAt: future(3600) },
      seven_day: { utilization: 0.73, resetsAt: future(5 * 86400) },
    },
  };
  /// The turn that hit the gated cap, from the day before.
  const fableTurn = {
    status: "rejected",
    rateLimitType: "seven_day_overage_included",
    isUsingOverage: false,
    unifiedWindows: {
      five_hour: { utilization: 0.28, resetsAt: future(3600) },
      seven_day: { utilization: 0.7, resetsAt: future(5 * 86400) },
      seven_day_overage_included: { utilization: 1, resetsAt: future(5 * 86400) },
    },
  };
  /// The later reading's windows over the earlier one's, which is what the store's
  /// per-key merge produces.
  const retained: Record<string, StoredUsageWindow> = {
    ...claudeStoredWindows(fableTurn, { model: "claude-fable-5-1", observedAt: FABLE_AT }),
    ...claudeStoredWindows(opusTurn, { model: "claude-opus-5", observedAt: OPUS_AT }),
  };

  it("renders the cap the newest reading never mentioned", () => {
    const view = claudeRateLimitView(opusTurn, retained, NOW);
    expect(view?.windows.map((w) => w.key)).toEqual([
      "five_hour",
      "seven_day",
      "seven_day_overage_included",
    ]);
  });

  it("keeps the refusal on the retained window while the newest reading says allowed", () => {
    // The tone has to come from the reading that measured *this* window. Claude's
    // `status` is account-level, so reading it off the newest reading would let an
    // Opus turn clear a Fable cap it never touched — and the cap is still in force.
    const view = claudeRateLimitView(opusTurn, retained, NOW);
    expect(view?.windows.map((w) => [w.key, w.limitReached])).toEqual([
      ["five_hour", undefined],
      ["seven_day", undefined],
      ["seven_day_overage_included", true],
    ]);
  });

  it("labels the retained window from the turn that delivered it", () => {
    // The gated window has no name of its own, and the model that named it is a
    // day old by now. Taking the label from the newest reading would call a Fable
    // cap "Weekly · Opus" for as long as it lasts.
    const view = claudeRateLimitView(opusTurn, retained, NOW);
    expect(view?.windows.find((w) => w.key === "seven_day_overage_included")?.label).toBe(
      "Weekly · Fable",
    );
  });

  it("dates each window by its own measurement", () => {
    const view = claudeRateLimitView(opusTurn, retained, NOW);
    expect(view?.windows.map((w) => [w.key, w.measuredAt])).toEqual([
      ["five_hour", OPUS_AT],
      ["seven_day", OPUS_AT],
      ["seven_day_overage_included", FABLE_AT],
    ]);
  });

  it("claims no age for a window whose reading carried no instant", () => {
    // The shape a file written before per-window instants restores as. Borrowing
    // the reading-level timestamp would date this window by when a different one
    // was measured.
    const undated = claudeStoredWindows(opusTurn, { model: "claude-opus-5" });
    const view = claudeRateLimitView(opusTurn, undated, NOW);
    expect(view?.windows.every((w) => w.measuredAt === undefined)).toBe(true);
  });

  it("clears a threshold flag the newest reading no longer reports", () => {
    // A reading that *does* contain the window replaces its context wholesale, so
    // a warning that has since cleared does not linger until the window resets.
    const warned = claudeStoredWindows(
      {
        status: "allowed_warning",
        rateLimitType: "five_hour",
        surpassedThreshold: 80,
        unifiedWindows: { five_hour: { utilization: 0.81, resetsAt: future(3600) } },
      },
      { observedAt: FABLE_AT },
    );
    expect(claudeRateLimitView(opusTurn, warned, NOW)?.windows[0]?.surpassedThreshold).toBe(80);
    const cleared = { ...warned, ...claudeStoredWindows(opusTurn, { observedAt: OPUS_AT }) };
    expect(
      claudeRateLimitView(opusTurn, cleared, NOW)?.windows[0]?.surpassedThreshold,
    ).toBeUndefined();
  });

  it("retires a window whose reset has passed, flag and all", () => {
    const expired = claudeStoredWindows(fableTurn, { model: "claude-fable-5-1" });
    const view = claudeRateLimitView(opusTurn, expired, NOW + 6 * 86400 * 1000);
    expect(view).toBeNull();
  });
});

describe("claudeRateLimitView fallback line", () => {
  const bare = { status: "rejected", rateLimitType: "five_hour", resetsAt: future(3600) };

  it("renders when the newest reading has no window map and nothing is retained", () => {
    const view = claudeRateLimitView(bare, undefined, NOW);
    expect(view?.fallback?.label).toBe("5-hour limit");
  });

  it("is suppressed by a retained window that is still live", () => {
    // New state that merging creates: the newest reading genuinely has no map, but
    // a bare reset date printed beside live meters reads as a sixth window.
    const retained = claudeStoredWindows(
      {
        status: "allowed",
        unifiedWindows: { seven_day: { utilization: 0.4, resetsAt: future(5 * 86400) } },
      },
      {},
    );
    expect(claudeRateLimitView(bare, retained, NOW)?.fallback).toBeNull();
  });

  it("is suppressed when the newest reading's windows were all filtered out", () => {
    // Pre-existing rule, and merging must not relax it: a *non-empty* container
    // whose entries were dropped on purpose stays authoritative, because falling
    // back there would override the per-window rules rather than fill a gap.
    //
    // The overage flag is here only to keep the view from collapsing to `null`, so
    // a suppressed fallback is distinguishable from nothing being displayable.
    const payload = {
      status: "allowed",
      rateLimitType: "five_hour",
      resetsAt: future(3600),
      isUsingOverage: true,
      overageResetsAt: future(6 * 86400),
      unifiedWindows: { five_hour: { utilization: 0.5, resetsAt: Math.floor(NOW / 1000) - 60 } },
    };
    const view = claudeView(payload, NOW, undefined);
    expect(view?.windows).toEqual([]);
    expect(view?.fallback).toBeNull();
  });
});

/// The account read's payload, shaped as Codex returns it. Field names are
/// camelCase here and snake_case in the rollout payload the old reader took —
/// they are different protocols, not a style choice.
///
/// `limitName: null` on the account-wide bucket is not an oversight in the
/// fixture: it is what every capture shows. Only the model reserve is named.
function accountPayload(buckets: Record<string, unknown>): unknown {
  return { ordinaryUsageAllowed: true, rateLimitsByLimitId: buckets };
}

/// Windows are built from the schema's shape rather than from the shape this
/// account happens to produce. Both live captures carry `secondary: null`, so a
/// fixture derived from them cannot exercise the two-window bucket that other
/// plans do produce — which is exactly how the second slot went unread.
function window(usedPercent: number, windowDurationMins: number, resetsIn = 86_400): unknown {
  return { usedPercent, windowDurationMins, resetsAt: future(resetsIn) };
}

const ACCOUNT_BUCKET = {
  limitId: "codex",
  limitName: null,
  normalModelSlug: null,
  primary: window(42, 10080),
  secondary: null,
};

const RESERVE_BUCKET = {
  limitId: "base_model_inference",
  limitName: "gpt-reserve",
  normalModelSlug: "gpt-5.6-luna",
  primary: window(5, 10080),
  secondary: null,
};

const view = (buckets: Record<string, unknown>): ReturnType<typeof codexAccountUsageView> =>
  codexAccountUsageView(accountPayload(buckets), NOW);

describe("codexAccountUsageView bucket selection", () => {
  it("renders an account-wide bucket", () => {
    const { windows } = view({ codex: ACCOUNT_BUCKET });
    expect(windows).toHaveLength(1);
    expect(windows[0]?.usedFraction).toBeCloseTo(0.42);
  });

  it("hides a model-specific reserve beside an account-wide quota", () => {
    // The whole point of reading the account: the reserve is a real quota with
    // real headroom, and showing it beside the allowance invites reading its
    // 95% remaining as the number that governs ordinary work.
    const { windows } = view({ codex: ACCOUNT_BUCKET, base_model_inference: RESERVE_BUCKET });
    expect(windows.map((w) => w.key)).toEqual(["codex:primary"]);
  });

  it("skips a bucket that carries no `normalModelSlug` field, and reports it", () => {
    // Absence is not null. Every field on a bucket is optional in the protocol
    // schema, so a server that stops emitting nulls produces this on a valid
    // response — treating it as "no model" would promote every reserve into the
    // account section. Reporting is what keeps that from emptying the panel in
    // silence.
    const { normalModelSlug: _dropped, ...noSlug } = ACCOUNT_BUCKET;
    const { windows, diagnostics } = view({ codex: noSlug });
    expect(windows).toEqual([]);
    expect(diagnostics).toEqual([{ kind: "bucket-without-model-association", limitId: "codex" }]);
  });

  it("reports nothing for an account whose only quota is a model reserve", () => {
    // Legitimately empty, not drift: nothing failed to read, there is simply
    // no account-wide allowance to draw.
    const { windows, diagnostics } = view({ base_model_inference: RESERVE_BUCKET });
    expect(windows).toEqual([]);
    expect(diagnostics).toEqual([]);
  });
});

describe("codexAccountUsageView bucket windows", () => {
  it("renders both windows of one bucket", () => {
    // A bucket is a container of up to two windows for the *same* limit,
    // typically a short one and a weekly one. Reading only `primary` drops the
    // second quota entirely.
    const { windows } = view({
      codex: { ...ACCOUNT_BUCKET, primary: window(12, 300, 1800), secondary: window(70, 10080) },
    });
    expect(windows.map((w) => [w.key, w.label])).toEqual([
      ["codex:primary", "5-hour limit"],
      ["codex:secondary", "Weekly · all models"],
    ]);
  });

  it("renders a bucket that reports only its secondary window", () => {
    const { windows } = view({
      codex: { ...ACCOUNT_BUCKET, primary: null, secondary: window(70, 10080) },
    });
    expect(windows.map((w) => w.key)).toEqual(["codex:secondary"]);
  });

  it("expires a bucket's windows independently", () => {
    // The failure this guards: the short window cycles, and with one window per
    // bucket the whole row vanishes while the weekly quota is still capped.
    const { windows } = view({
      codex: {
        ...ACCOUNT_BUCKET,
        primary: window(100, 300, -60),
        secondary: window(98, 10080),
      },
    });
    expect(windows.map((w) => w.key)).toEqual(["codex:secondary"]);
    expect(windows[0]?.usedFraction).toBeCloseTo(0.98);
  });

  it("reports a window whose percentage is unreadable", () => {
    const bad = { ...ACCOUNT_BUCKET, primary: { usedPercent: "42", resetsAt: future(86_400) } };
    const { windows, diagnostics } = view({ codex: bad });
    expect(windows).toEqual([]);
    expect(diagnostics).toEqual([
      { kind: "window-without-usable-percent", limitId: "codex", slot: "primary" },
    ]);
  });

  it("keeps a window that reports no reset", () => {
    // Without a reset there is no way to prove the percentage stale, so it
    // stands — the same rule the Claude reader follows.
    const noReset = { ...ACCOUNT_BUCKET, primary: { usedPercent: 42, windowDurationMins: 10080 } };
    const { windows } = view({ codex: noReset });
    expect(windows).toHaveLength(1);
    expect(windows[0]?.resetsAtMs).toBeNull();
  });

  it("skips a windowless bucket", () => {
    // Observed on a refused turn: a bucket arrives with both slots null.
    const { windows } = view({ premium: { ...ACCOUNT_BUCKET, primary: null, secondary: null } });
    expect(windows).toEqual([]);
  });
});

describe("codexAccountUsageView exhaustion", () => {
  it("marks a spent quota from the measurement alone", () => {
    // Codex also sends a reason code naming why a limit was hit, and this reader
    // deliberately ignores it: four of its five values are team-billing states
    // that say nothing about a usage window, and deciding which bar the fifth
    // applied to produced a defect in two consecutive review rounds. 100% used
    // is what fills the bar and what marks it.
    const { windows } = view({ codex: { ...ACCOUNT_BUCKET, primary: window(100, 10080) } });
    expect(windows[0]?.usedFraction).toBe(1);
    expect(windows[0]?.limitReached).toBe(true);
  });

  it("leaves a quota below 100% unmarked", () => {
    const { windows } = view({ codex: { ...ACCOUNT_BUCKET, primary: window(99, 10080) } });
    expect(windows[0]?.limitReached).toBeUndefined();
  });

  it("ignores the reason code entirely", () => {
    // Same payload with and without every reason code Codex can send; the
    // rendered rows are identical. This is what keeps a rename or a sixth value
    // upstream from changing anything the user sees.
    const plain = view({ codex: { ...ACCOUNT_BUCKET, primary: window(100, 10080) } }).windows;
    for (const reason of [
      "rate_limit_reached",
      "workspace_owner_credits_depleted",
      "workspace_member_credits_depleted",
      "workspace_owner_usage_limit_reached",
      "workspace_member_usage_limit_reached",
      "some_future_value",
    ]) {
      const withReason = view({
        codex: { ...ACCOUNT_BUCKET, primary: window(100, 10080), rateLimitReachedType: reason },
      }).windows;
      expect(withReason).toEqual(plain);
    }
  });
});

describe("codexAccountUsageView labels", () => {
  it("labels an account-wide weekly quota in the harness-shared vocabulary", () => {
    // The same string Claude's `seven_day` row uses. Both halves are read
    // rather than assumed: the duration is stated by the payload, and "all
    // models" is what passing the `normalModelSlug === null` filter *means*.
    expect(view({ codex: ACCOUNT_BUCKET }).windows[0]?.label).toBe("Weekly · all models");
  });

  it("labels an account-wide 5-hour quota with the shared string too", () => {
    const fiveHour = { ...ACCOUNT_BUCKET, primary: window(12, 300, 1800) };
    expect(view({ codex: fiveHour }).windows[0]?.label).toBe("5-hour limit");
  });

  it("falls back to Codex's own name for a duration we do not recognize", () => {
    const odd = { ...ACCOUNT_BUCKET, limitName: "Monthly", primary: window(12, 43_200) };
    expect(view({ codex: odd }).windows[0]?.label).toBe("Monthly");
  });

  it("falls back to a neutral noun when there is nothing to name it with", () => {
    const bare = { ...ACCOUNT_BUCKET, primary: { usedPercent: 12, resetsAt: future(86_400) } };
    expect(view({ codex: bare }).windows[0]?.label).toBe("Quota");
  });

  it("leaves two same-duration account quotas sharing a label, distinct by key", () => {
    // Pins today's behaviour rather than disambiguating: no supported plan
    // produces two account-wide windows of equal length, and the identifiers a
    // fallback would reach for are shared by a bucket's own two windows. If
    // this ever fires in the wild, the rows are still separable by reset time.
    const { windows } = view({ a: { ...ACCOUNT_BUCKET }, b: { ...ACCOUNT_BUCKET, limitId: "b" } });
    expect(windows.map((w) => w.label)).toEqual(["Weekly · all models", "Weekly · all models"]);
    expect(new Set(windows.map((w) => w.key)).size).toBe(2);
  });
});

/// The reader run against the **real** captured response, rather than against
/// fixtures shaped by hand from the same understanding that wrote the reader.
///
/// The capture is the one taken the moment the account's weekly window rolled
/// over; it is checked in under the harness crate because that is where the
/// Rust read's own tests consume it. Reading the same bytes from both sides is
/// the point — a hand-built fixture agreeing with the code that reads it proves
/// only that they were written together.
///
/// What it **cannot** catch is a shape this account's plan does not produce.
/// Both captures carry `secondary: null`, which is how the second window slot
/// went unread; the fixtures above are built from the schema for that reason.
describe("codexAccountUsageView against the recorded account response", () => {
  const captured = JSON.parse(
    readFileSync(
      resolve(
        import.meta.dirname,
        "../../../crates/harness/tests/fixtures/codex/account-rate-limits-healthy.jsonl",
      ),
      "utf8",
    )
      .split("\n")
      .find((line) => line.includes('"id":1'))!,
  ).result as { rateLimitsByLimitId: Record<string, { primary: { resetsAt: number } }> };

  // An hour before the account-wide bucket's reset, so the reset-passed rule
  // does not retire the capture as the recorded timestamps recede into the past.
  const justBeforeReset = (captured.rateLimitsByLimitId.codex!.primary.resetsAt - 3600) * 1000;

  it("renders the account-wide quota and hides the model reserve", () => {
    const { windows } = codexAccountUsageView(captured, justBeforeReset);
    expect(windows.map((w) => w.key)).toEqual(["codex:primary"]);
  });

  it("reads the recovered account as healthy, labelled from its real window", () => {
    // Properties of the real payload rather than of the fixture author: the
    // account-wide bucket carries a 10080-minute window and `limitName: null`,
    // so the shared label has to come from the duration; and a recovered window
    // clears its exhaustion flag.
    const [quota] = codexAccountUsageView(captured, justBeforeReset).windows;
    expect(quota?.label).toBe("Weekly · all models");
    expect(quota?.limitReached).toBeUndefined();
    expect(quota?.usedFraction).toBe(0);
  });

  it("reports nothing unreadable in a real response", () => {
    // The drift detector, against real bytes: if Codex stops emitting the field
    // that separates an allowance from a reserve, this is what says so.
    expect(codexAccountUsageView(captured, justBeforeReset).diagnostics).toEqual([]);
  });
});

describe("codexAccountUsageView diagnostics are time-independent", () => {
  it("reports the same diagnostics at two far-apart instants", () => {
    // The invariant that makes it safe to run this reader twice per read — once
    // to log, once to render. The payload must actually *produce* diagnostics or
    // this compares two empty arrays and proves nothing.
    const { normalModelSlug: _dropped, ...unclassifiable } = ACCOUNT_BUCKET;
    const payload = {
      rateLimitsByLimitId: {
        unclassifiable,
        bad: { ...ACCOUNT_BUCKET, primary: { usedPercent: "nope", resetsAt: future(86_400) } },
      },
    };
    const early = codexAccountUsageView(payload, 0).diagnostics;
    const late = codexAccountUsageView(payload, future(10 * 365 * 86_400) * 1000).diagnostics;
    expect(early.length).toBeGreaterThan(0);
    expect(late).toEqual(early);
  });
});

describe("codexAccountUsageView input validation", () => {
  it.each([
    ["a non-object payload", "nope"],
    ["null", null],
    ["a payload with no bucket map", { ordinaryUsageAllowed: true }],
    ["a null bucket map", { rateLimitsByLimitId: null }],
    ["a non-object bucket map", { rateLimitsByLimitId: "nope" }],
    ["an empty bucket map", { rateLimitsByLimitId: {} }],
  ])("returns no windows for %s", (_case, payload) => {
    expect(codexAccountUsageView(payload, NOW).windows).toEqual([]);
  });
});

/// Claude's hard wall, verbatim from a rollout that hit the Fable weekly cap on
/// 2026-09-18. The account-wide windows still had room, which is why the refusal
/// has to land on one window rather than on the harness.
describe("claudeRateLimitView at the wall", () => {
  const rejected = {
    status: "rejected",
    rateLimitType: "seven_day_overage_included",
    isUsingOverage: false,
    unifiedWindows: {
      five_hour: { utilization: 0.28, resetsAt: future(3600) },
      seven_day: { utilization: 0.7, resetsAt: future(5 * 86400) },
      seven_day_overage_included: { utilization: 1, resetsAt: future(5 * 86400) },
    },
  };

  it("flags the window the payload names and leaves its siblings measured", () => {
    const view = claudeView(rejected, NOW, "claude-fable-5-1");
    expect(view?.windows.map((w) => [w.label, w.usedFraction, w.limitReached])).toEqual([
      ["5-hour limit", 0.28, undefined],
      ["Weekly · all models", 0.7, undefined],
      ["Weekly · Fable", 1, true],
    ]);
  });

  it("does not overwrite the measurement, unlike the Codex reader", () => {
    // Claude reports the blocked window's real utilization in the same payload
    // that refuses, so there is nothing to infer. A reading below the cap stays
    // below it and is flagged, rather than being rounded up to a full bar.
    const belowCap = {
      ...rejected,
      unifiedWindows: {
        seven_day_overage_included: { utilization: 0.97, resetsAt: future(5 * 86400) },
      },
    };
    const view = claudeView(belowCap, NOW, "claude-fable-5-1");
    expect(view?.windows[0]?.usedFraction).toBe(0.97);
    expect(view?.windows[0]?.limitReached).toBe(true);
  });

  it("leaves every window unflagged while the status is allowed", () => {
    const view = claudeView({ ...rejected, status: "allowed" }, NOW, "claude-fable-5-1");
    expect(view?.windows.every((w) => w.limitReached === undefined)).toBe(true);
  });

  it("flags nothing when the refusal names a window the reader drops", () => {
    // Same rule the threshold warning already follows: an unrecognized key is
    // dropped rather than labelled by guesswork, and its flag goes with it.
    const view = claudeView(
      { ...rejected, rateLimitType: "seven_day_something_new" },
      NOW,
      "claude-fable-5-1",
    );
    expect(view?.windows.every((w) => w.limitReached === undefined)).toBe(true);
  });
});

describe("claudeRateLimitView on an overage turn", () => {
  /// `rejected` is the same status the hard wall uses, but an overage turn is
  /// *served*: the quota is spent and Anthropic bills credits for work it still
  /// does. Recorded shape, harness-behavior.md §1.4.
  const overaging = {
    status: "rejected",
    rateLimitType: "seven_day",
    isUsingOverage: true,
    overageResetsAt: future(6 * 86400),
    unifiedWindows: {
      five_hour: { utilization: 0.3, resetsAt: future(3600) },
      seven_day: { utilization: 1, resetsAt: future(5 * 86400) },
    },
  };

  it("flags the spent window even though requests still succeed", () => {
    // The allowance is gone and paid credits cost far more than it did, so the
    // card stays in the warning tone for as long as the state lasts. Leaving it
    // neutral because the turn was served is what hid the expensive state.
    const view = claudeView(overaging, NOW, undefined);
    expect(view?.windows.find((w) => w.key === "seven_day")?.limitReached).toBe(true);
    expect(view?.windows.find((w) => w.key === "five_hour")?.limitReached).toBeUndefined();
  });

  it("reports the credits escalation, which is what says work is continuing", () => {
    const view = claudeView(overaging, NOW, undefined);
    expect(view?.overage).toEqual({ resetsAtMs: overaging.overageResetsAt * 1000 });
  });

  it("flags the same window on a refusal, with no escalation beside it", () => {
    // The captured wall carries `isUsingOverage: false`: the bar reads the same,
    // and the absent escalation is what separates refused from billed.
    const view = claudeView({ ...overaging, isUsingOverage: false }, NOW, undefined);
    expect(view?.windows.find((w) => w.key === "seven_day")?.limitReached).toBe(true);
    expect(view?.overage).toBeNull();
  });

  it("keeps a retained paid window flagged after an ungated turn drops the escalation", () => {
    // **Pins current behavior on an unresolved question (harness-behavior.md
    // G37), so a later change to it is deliberate.** An Opus turn is billed on
    // its model-gated cap; a Sonnet turn then reports no overage and never
    // touches that cap. The cap stays flagged (its own context says
    // `rejected`) and the escalation, read from the newest reading only, goes
    // away. That is truthful if `isUsingOverage` describes the turn that
    // reported it — the Sonnet turn was not billed — and wrong if it describes
    // the account, which no capture can settle while overage is disabled on
    // the development org. A red bar with no line claims the allowance is
    // spent and nothing more; the README says so.
    const opusOverage = {
      status: "rejected",
      rateLimitType: "seven_day_opus",
      isUsingOverage: true,
      overageResetsAt: future(6 * 86400),
      unifiedWindows: {
        five_hour: { utilization: 0.4, resetsAt: future(3600) },
        seven_day_opus: { utilization: 1, resetsAt: future(5 * 86400) },
      },
    };
    const sonnetLater = {
      status: "allowed",
      isUsingOverage: false,
      unifiedWindows: { five_hour: { utilization: 0.41, resetsAt: future(3600) } },
    };
    const retained: Record<string, StoredUsageWindow> = {
      ...claudeStoredWindows(opusOverage, {
        model: "claude-opus-5-5",
        observedAt: "2026-09-17T11:00:00.000Z",
      }),
      ...claudeStoredWindows(sonnetLater, {
        model: "claude-sonnet-5",
        observedAt: "2026-09-17T11:30:00.000Z",
      }),
    };
    const view = claudeRateLimitView(sonnetLater, retained, NOW);
    expect(view?.windows.find((w) => w.key === "seven_day_opus")?.limitReached).toBe(true);
    expect(view?.windows.find((w) => w.key === "five_hour")?.limitReached).toBeUndefined();
    expect(view?.overage).toBeNull();
  });
});

describe("codexAccountUsageView credits escalation", () => {
  /// The account-wide bucket as a `team` account reports it with the 5-hour
  /// window spent and credits behind it: `ordinaryUsageAllowed: false` at the
  /// top level, `credits.hasCredits: true` on the bucket, and every turn still
  /// completing. Recorded as the `-credits` fixture.
  const spentOnCredits = {
    ...ACCOUNT_BUCKET,
    primary: window(100, 300),
    secondary: window(41, 10080),
    credits: { hasCredits: true, unlimited: false, balance: null },
  };
  const read = (
    ordinaryUsageAllowed: unknown,
    buckets: Record<string, unknown>,
  ): ReturnType<typeof codexAccountUsageView> =>
    codexAccountUsageView({ ordinaryUsageAllowed, rateLimitsByLimitId: buckets }, NOW);

  it("reports the escalation when included usage is blocked and credits stand behind it", () => {
    expect(read(false, { codex: spentOnCredits }).overage).toEqual({ resetsAtMs: null });
  });

  it("keeps the spent bar flagged beside the escalation", () => {
    // Both signals, deliberately: the bar says the allowance is gone, the line
    // says the work is continuing and costing more.
    const { windows } = read(false, { codex: spentOnCredits });
    expect(windows.find((w) => w.key === "codex:primary")?.limitReached).toBe(true);
    expect(windows.find((w) => w.key === "codex:secondary")?.limitReached).toBeUndefined();
  });

  it("reports nothing when the account has no credits — the refused state", () => {
    const refused = {
      ...spentOnCredits,
      credits: { hasCredits: false, unlimited: false, balance: "0" },
    };
    const { windows, overage } = read(false, { codex: refused });
    expect(overage).toBeNull();
    expect(windows.find((w) => w.key === "codex:primary")?.limitReached).toBe(true);
  });

  it("reports nothing while included usage is still allowed, whatever the credits say", () => {
    // Credits on the account are not credits being spent.
    expect(read(true, { codex: spentOnCredits }).overage).toBeNull();
  });

  it.each([
    ["null", null],
    ["absent", undefined],
    ["a string", "false"],
  ])("reads an %s permission flag as no statement, not as blocked", (_, flag) => {
    // The schema: "Null means unavailable; clients must not infer recovery from
    // percentages or reset times." The same holds for the opposite inference.
    expect(read(flag, { codex: spentOnCredits }).overage).toBeNull();
  });

  it("ignores credits on a model reserve", () => {
    // The reserve carries `credits: null` in every capture; a future value there
    // would describe the reserve, not the allowance the escalation explains.
    const reserve = { ...RESERVE_BUCKET, credits: { hasCredits: true, unlimited: false } };
    const allowance = { ...spentOnCredits, credits: null };
    expect(read(false, { codex: allowance, base_model_inference: reserve }).overage).toBeNull();
  });

  it("tolerates a malformed credits object", () => {
    expect(read(false, { codex: { ...spentOnCredits, credits: "yes" } }).overage).toBeNull();
    expect(read(false, { codex: { ...spentOnCredits, credits: {} } }).overage).toBeNull();
  });

  it("retires with the spent window once that window's reset has passed", () => {
    // The bars drop on their reset; a line gated on the account flags alone
    // outlived them, and a card redrawn from an old reading showed "using
    // credits" under a healthy weekly bar. The reset does not prove included
    // usage is back — it makes the old claim unsupported, same as the bar.
    const cycled = { ...spentOnCredits, primary: window(100, 300, -60) };
    const { windows, overage } = read(false, { codex: cycled });
    expect(windows.map((w) => w.key)).toEqual(["codex:secondary"]);
    expect(overage).toBeNull();
  });

  it("stays up for a spent window that reports no reset, as its bar does", () => {
    const unreset = { ...spentOnCredits, primary: { usedPercent: 100, windowDurationMins: 300 } };
    expect(read(false, { codex: unreset }).overage).toEqual({ resetsAtMs: null });
  });

  it("needs a spent window on screen, not merely blocked included usage", () => {
    // Blocked below 100% is a state no plan has produced; if one does, the
    // card makes no billing claim rather than a possibly false one.
    const belowFull = { ...spentOnCredits, primary: window(99, 300) };
    expect(read(false, { codex: belowFull }).overage).toBeNull();
  });

  it("reads credits and the spent window off the same quota", () => {
    // A plan carrying two account-wide limits: one's credits must not vouch
    // for the other's spent window.
    const spentNoCredits = { ...spentOnCredits, limitId: "five_hour", credits: null };
    const creditsNotSpent = {
      ...ACCOUNT_BUCKET,
      limitId: "weekly",
      primary: window(41, 10080),
      credits: { hasCredits: true, unlimited: false, balance: null },
    };
    expect(read(false, { five_hour: spentNoCredits, weekly: creditsNotSpent }).overage).toBeNull();
    const creditsAndSpent = { ...creditsNotSpent, primary: window(100, 10080) };
    expect(read(false, { five_hour: spentNoCredits, weekly: creditsAndSpent }).overage).toEqual({
      resetsAtMs: null,
    });
  });

  it.each([
    "workspace_owner_credits_depleted",
    "workspace_member_credits_depleted",
    "workspace_owner_usage_limit_reached",
    "workspace_member_usage_limit_reached",
  ])("is vetoed by the %s reason code, which states paid work is refused", (code) => {
    const { windows, overage } = read(false, {
      codex: { ...spentOnCredits, rateLimitReachedType: code },
    });
    expect(overage).toBeNull();
    // The veto reads the code as a veto and nothing else: the bars are untouched.
    expect(windows.find((w) => w.key === "codex:primary")?.limitReached).toBe(true);
  });

  it.each([
    ["rate_limit_reached", "rate_limit_reached"],
    ["an unknown code", "some_future_value"],
  ])("is not vetoed by %s", (_, code) => {
    // `rate_limit_reached` is the included allowance being spent — the state
    // the line describes — and the credits capture reports `null` there, so
    // neither is evidence of refused paid work. Hiding a true billing warning
    // is the harm this line exists to prevent; a false one is corrected by the
    // user's next refused turn.
    expect(
      read(false, { codex: { ...spentOnCredits, rateLimitReachedType: code } }).overage,
    ).toEqual({ resetsAtMs: null });
  });

  it("is vetoed by a reported spend control, and by nothing weaker", () => {
    expect(
      read(false, { codex: { ...spentOnCredits, spendControlReached: true } }).overage,
    ).toBeNull();
    for (const notReached of [false, null, undefined, "true"]) {
      expect(
        read(false, { codex: { ...spentOnCredits, spendControlReached: notReached } }).overage,
      ).toEqual({ resetsAtMs: null });
    }
  });
});

describe("codexAccountUsageView against the recorded credits-covered response", () => {
  const captured = JSON.parse(
    readFileSync(
      resolve(
        import.meta.dirname,
        "../../../crates/harness/tests/fixtures/codex/account-rate-limits-credits.jsonl",
      ),
      "utf8",
    )
      .split("\n")
      .find((line) => line.includes('"id":1'))!,
  ).result as { rateLimitsByLimitId: Record<string, { primary: { resetsAt: number } }> };

  const justBeforeReset = (captured.rateLimitsByLimitId.codex!.primary.resetsAt - 60) * 1000;

  it("renders the spent 5-hour window beside the healthy weekly one", () => {
    const { windows } = codexAccountUsageView(captured, justBeforeReset);
    expect(windows.map((w) => [w.key, w.label, w.usedFraction, w.limitReached])).toEqual([
      ["codex:primary", "5-hour limit", 1, true],
      ["codex:secondary", "Weekly · all models", 0.41, undefined],
    ]);
  });

  it("reports the credits escalation from the real bytes", () => {
    expect(codexAccountUsageView(captured, justBeforeReset).overage).toEqual({ resetsAtMs: null });
  });

  it("drops the escalation with the 5-hour bar once its reset has passed", () => {
    // The same reading a minute after the reset, which is what a card redrawn
    // before a fresh read sees: the weekly bar alone, and no billing claim the
    // reading can no longer support.
    const justAfterReset = (captured.rateLimitsByLimitId.codex!.primary.resetsAt + 60) * 1000;
    const { windows, overage } = codexAccountUsageView(captured, justAfterReset);
    expect(windows.map((w) => [w.key, w.limitReached])).toEqual([["codex:secondary", undefined]]);
    expect(overage).toBeNull();
  });

  it("reports nothing unreadable", () => {
    expect(codexAccountUsageView(captured, justBeforeReset).diagnostics).toEqual([]);
  });
});

/// The stored map agent access reads for `get_usage` (`ops/usage.rs`), with
/// what it reports. The meter draws a subset of that: the same keys, fractions,
/// resets, and instants, so the two readers cannot drift apart silently.
describe("the shared usage fixture", () => {
  type ExpectedWindow = {
    key: string;
    scope: "account" | "model" | "model_pool";
    used_fraction: number;
    resets_at: string | null;
    observed_at?: string;
  };
  type Case = {
    name: string;
    now: string;
    harnesses: {
      claude_code?: { payload: unknown; windows: Record<string, StoredUsageWindow> };
      codex?: { payload: unknown };
      antigravity?: { payload: unknown };
    };
    expected: {
      claude_code?: { windows: ExpectedWindow[] };
      codex?: { windows: ExpectedWindow[] };
      antigravity?: { windows: ExpectedWindow[] };
    };
  };
  const fixture = JSON.parse(
    readFileSync(resolve(__dirname, "../../tests/fixtures/usage-readings.json"), "utf8"),
  ) as { cases: Case[] };
  const iso = (ms: number): string => new Date(ms).toISOString().replace(".000Z", "Z");

  it("holds cases", () => {
    expect(fixture.cases.length).toBeGreaterThanOrEqual(2);
  });

  const antigravityLabels: Record<string, string> = {
    "gemini-5h": "5-hour · Gemini",
    "gemini-weekly": "Weekly · Gemini",
    "3p-weekly": "Weekly · Claude/GPT",
    "research-5h": "5-hour · Research Models",
    "research-weekly": "Weekly · Research Models",
    "research-month": "Monthly · Research Models",
  };

  for (const c of fixture.cases) {
    const nowMs = Date.parse(c.now);
    if (c.harnesses.claude_code !== undefined) {
      it(`${c.name}: draws the Claude windows agent access reports, in the same order`, () => {
        const stored = c.harnesses.claude_code!;
        const view = claudeRateLimitView(stored.payload, stored.windows, nowMs);
        expect(
          view?.windows.map((w) => ({
            key: w.key,
            used_fraction: w.usedFraction,
            resets_at: w.resetsAtMs === null ? null : iso(w.resetsAtMs),
            observed_at: w.measuredAt,
          })),
        ).toEqual(
          c.expected.claude_code?.windows.map((w) => ({
            key: w.key,
            used_fraction: w.used_fraction,
            resets_at: w.resets_at,
            observed_at: w.observed_at,
          })),
        );
      });
    }
    if (c.harnesses.antigravity !== undefined) {
      it(`${c.name}: draws the named and used Antigravity windows without requiring membership`, () => {
        const view = antigravityAccountWindows(c.harnesses.antigravity!.payload, nowMs);
        expect(
          view.map((w) => ({
            key: w.key,
            label: w.label,
            used_fraction: w.usedFraction,
            resets_at: w.resetsAtMs === null ? null : iso(w.resetsAtMs),
            exhausted: w.limitReached === true,
          })),
        ).toEqual(
          c.expected.antigravity?.windows
            .filter((w) => w.scope === "model_pool" && w.key in antigravityLabels)
            .map((w) => ({
              key: w.key,
              label: antigravityLabels[w.key],
              used_fraction: w.used_fraction,
              resets_at: w.resets_at,
              exhausted: w.used_fraction === 1,
            })),
        );
      });
    }
    if (c.harnesses.codex !== undefined) {
      it(`${c.name}: draws the account-scoped Codex windows agent access reports, and no reserve`, () => {
        const view = codexAccountUsageView(c.harnesses.codex!.payload, nowMs);
        expect(
          view.windows.map((w) => ({
            key: w.key.replace(":", "."),
            used_fraction: w.usedFraction,
            resets_at: w.resetsAtMs === null ? null : iso(w.resetsAtMs),
          })),
        ).toEqual(
          c.expected.codex?.windows
            .filter((w) => w.scope === "account")
            .map((w) => ({ key: w.key, used_fraction: w.used_fraction, resets_at: w.resets_at })),
        );
      });
    }
  }
});

describe("Antigravity meter edge cases", () => {
  it.each([
    ["invalid", { remaining_fraction: -1 }],
    ["expired", { reset_time: "2026-12-04T22:44:00Z" }],
    ["unused", { remaining_fraction: 1, reset_time: "1970-01-01T00:00:00Z" }],
  ] as const)("keeps the first displayable bucket after an %s copy of its ID", (_, rejected) => {
    const now = Date.parse("2026-12-04T22:45:00Z");
    const gemini = { id: "gemini-5h", window: "5h", remaining_fraction: 0.75 };
    const sibling = { id: "3p-5h", window: "5h", remaining_fraction: 0.5 };
    const groups = [
      { buckets: [{ ...gemini, ...rejected }] },
      { buckets: [gemini] },
      { buckets: [{ ...gemini, remaining_fraction: 0.1 }, sibling] },
    ];
    expect(antigravityAccountWindows({ groups }, now).map((w) => [w.key, w.usedFraction])).toEqual([
      ["gemini-5h", 0.25],
      ["3p-5h", 0.5],
    ]);
  });

  it("keeps named buckets with invalid resets and warns only at exact exhaustion", () => {
    const now = Date.parse("2026-12-04T22:45:00Z");
    const buckets = [
      { id: "3p-5h", window: "5h", remaining_fraction: 0.001, reset_time: "2026-12-07 01:02:03Z" },
      { id: "gemini-5h", window: "5h", remaining_fraction: 1, reset_time: "2026-02-30T00:00:00Z" },
      {
        id: "gemini-weekly",
        window: "weekly",
        remaining_fraction: 0,
        reset_time: "2026-12-07t01:02:03z",
      },
    ];
    const rows = antigravityAccountWindows({ groups: [{ buckets }] }, now);
    expect(rows.map((w) => [w.label, w.resetsAtMs, w.limitReached])).toEqual([
      ["5-hour · Claude/GPT", null, undefined],
      ["5-hour · Gemini", null, undefined],
      ["Weekly · Gemini", Date.parse("2026-12-07T01:02:03Z"), true],
    ]);
    expect(Math.round(rows[0]!.usedFraction * 100)).toBe(100);
  });
});
