import type { HarnessKind } from "$lib/types";

/// Frontend mirrors of the per-harness capability predicates on
/// `HarnessKind` in `crates/core/src/harness.rs`.
///
/// **Mirrors, not the authority.** The backend refuses independently; these
/// exist so the UI never offers an action that would be refused. When a
/// predicate changes there, change it here — a stale mirror shows a menu item
/// that always errors, or hides one that would work.

/// Whether Switchboard can drive this harness's **manual context compaction**.
///
/// Claude Code and Codex. Claude's CLI intercepts `/compact` locally, and Codex
/// compacts through a request to its app-server, so neither sees the command as
/// a prompt. Antigravity can't compact. Sending it a `/compact` *prompt* is not
/// a substitute and is worse than refusing: the model answers with a claim that
/// it compacted while nothing did, so the user believes their context shrank
/// when it did not.
export function supportsManualCompaction(harness: HarnessKind | undefined): boolean {
  return harness === "claude_code" || harness === "codex";
}

/// Whether Switchboard can ask this harness for a **context breakdown** — what
/// is occupying the agent's context window.
///
/// Claude Code only, guarding against the same hazard as compaction: Claude's
/// CLI intercepts `/context` locally and answers with a structured measurement,
/// while the other two have no such interception, so the command reaches the
/// model as an ordinary message and is answered with an invented breakdown.
/// Every figure in that answer looks like a measurement, which makes it worse
/// than no panel at all.
export function supportsContextReport(harness: HarnessKind | undefined): boolean {
  return harness === "claude_code";
}

export type AccountUsageHarness = Extract<HarnessKind, "codex" | "antigravity">;

/// These harnesses have separate account reads, not per-turn usage events.
export function supportsAccountUsageRead(
  harness: HarnessKind | undefined,
): harness is AccountUsageHarness {
  return harness === "codex" || harness === "antigravity";
}

/// Whether the compose box offers **Fork** for this harness: send this message
/// to a new agent that inherits the conversation so far.
///
/// Claude Code and Codex. They fork differently (Claude's branch comes into
/// existence as its first turn, Codex's is created first and then sent to), but
/// the compose action is the same for both. Antigravity forks only server-side,
/// on its own initiative, so Switchboard can't offer it.
export function supportsComposeFork(harness: HarnessKind | undefined): boolean {
  return harness === "claude_code" || harness === "codex";
}

/// Whether this harness can fork **without a turn**: the new agent exists, with
/// the conversation inherited, before anything is sent to it.
///
/// Codex only (`HarnessKind::supports_fork_without_turn`). Two things follow
/// from it: such a fork's earlier conversation can be shown as soon as it is
/// created, and it can be offered on its own, as the agent card's Fork item.
/// A Claude branch can only come into existence as a turn, so it can't.
export function supportsForkWithoutTurn(harness: HarnessKind | undefined): boolean {
  return harness === "codex";
}
