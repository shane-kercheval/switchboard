import { placeRegisteredFork } from "../../../tests/forkPlacementFixture";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tick } from "svelte";
import type {
  AgentRecord,
  AgentSessionFingerprint,
  ConversationItem,
  ProjectConversation,
  ProjectListing,
  TurnOutcome,
} from "$lib/types";

const invokeMock = vi.fn(
  async (_cmd: string, _args?: Record<string, unknown>): Promise<unknown> => undefined,
);
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => invokeMock(cmd, args),
}));
// Capture per-agent channel callbacks so a test can fire real backend events
// (the fork-history refresh is driven from the `turn_end` boundary, so a
// synthetic hook call would test the wiring rather than the behaviour).
const listeners = new Map<string, (e: { payload: unknown }) => void>();
/// Default: record the callback and succeed. A test can override this to make a
/// specific channel's subscription fail.
const listenMock = vi.fn(async (name: string, cb: (e: { payload: unknown }) => void) => {
  listeners.set(name, cb);
  return vi.fn();
});
vi.mock("@tauri-apps/api/event", () => ({
  listen: (name: string, cb: (e: { payload: unknown }) => void) => listenMock(name, cb),
}));

function deferred<T>(): { promise: Promise<T>; resolve: (value: T) => void } {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

/// Let pending IPC replies and the work queued behind them run. The fake IPC
/// resolves at once, but a read is several awaits deep, so one microtask is not
/// enough to observe that it happened, or that it didn't.
async function flushAsync(): Promise<void> {
  for (let i = 0; i < 5; i += 1) await new Promise((r) => setTimeout(r, 0));
}

function fireTo(channel: string, payload: unknown): void {
  const cb = listeners.get(channel);
  if (cb === undefined) throw new Error(`no listener for ${channel}`);
  cb({ payload });
}

const PROJECT_1 = "00000000-0000-7000-8000-0000000000f1";
const PROJECT_2 = "00000000-0000-7000-8000-0000000000f2";
const PROJECT_3 = "00000000-0000-7000-8000-0000000000f3";
const AGENT_1 = "00000000-0000-7000-8000-00000000000a";
const AGENT_2 = "00000000-0000-7000-8000-00000000000b";

function project(id: string, lastActivity: string): ProjectListing {
  return {
    id,
    name: `proj-${id.slice(-2)}`,
    created_at: "2026-05-16T00:00:00Z",
    directory: `/work/${id.slice(-2)}`,
    directory_available: true,
    last_activity: lastActivity,
    archived: false,
  };
}

function agent(id: string, projectId: string): AgentRecord {
  return {
    id,
    project_id: projectId,
    name: `agent-${id.slice(-1)}`,
    harness: "claude_code",
    session_locator: null,
    model: null,
    effort: null,
    model_choices: [],
    effort_choices: [],
    compaction_limit: "1m",
    created_at: "2026-05-16T00:00:00Z",
  };
}

async function loadWorkspaceState() {
  return await import("./workspace.svelte");
}

async function loadAgentState() {
  return await import("./index.svelte");
}

const observerStops: (() => void)[] = [];

beforeEach(() => {
  invokeMock.mockReset();
});

afterEach(async () => {
  for (const stop of observerStops.splice(0)) stop();
  const state = await loadAgentState();
  state._testing.reset();
  const ws = await loadWorkspaceState();
  ws._testing.reset();
  const layoutStore = await import("$lib/layout.svelte");
  layoutStore._testing.reset();
  const prefs = await import("$lib/preferences.svelte");
  prefs._testing.reset();
  const workflows = await import("$lib/state/workflows.svelte");
  workflows._testing.reset();
  const tracker = await import("./sendCompletion");
  tracker._testing.reset();
  const reading = await import("./readingMode.svelte");
  reading._testing.reset();
});

describe("workspace project activity", () => {
  it("sorts mixed-precision project activity chronologically", async () => {
    const ws = await loadWorkspaceState();
    ws.projects.list = [
      project(PROJECT_1, "2026-05-25T12:00:00Z"),
      project(PROJECT_2, "2026-05-25T12:00:00.500Z"),
    ];

    ws.recordProjectsActivityLocally([PROJECT_1], "2026-05-25T12:00:00Z");

    expect(ws.projects.list.map((item) => item.id)).toEqual([PROJECT_2, PROJECT_1]);
  });

  it("accepts a valid activity override but rejects an invalid one", async () => {
    const ws = await loadWorkspaceState();
    ws.projects.list = [project(PROJECT_1, "invalid")];

    ws.recordProjectsActivityLocally([PROJECT_1], "2026-05-25T12:00:00Z");
    expect(ws.projects.list[0]?.last_activity).toBe("2026-05-25T12:00:00Z");

    ws.recordProjectsActivityLocally([PROJECT_1], "still-invalid");
    expect(ws.projects.list[0]?.last_activity).toBe("2026-05-25T12:00:00Z");
  });

  it("selects the chronologically oldest unread project across mixed precision", async () => {
    const ws = await loadWorkspaceState();
    ws.projects.list = [
      project(PROJECT_2, "2026-05-25T12:00:00.500Z"),
      project(PROJECT_1, "2026-05-25T12:00:00Z"),
    ];
    ws.backgroundCompletedProjectIds[PROJECT_1] = true;
    ws.backgroundCompletedProjectIds[PROJECT_2] = true;

    expect(ws.nextUnreadCompletedProjectId()).toBe(PROJECT_1);
  });

  it("records a shared local activity timestamp and preserves stable order within the batch", async () => {
    const ws = await loadWorkspaceState();
    ws.projects.list = [
      project(PROJECT_2, "2026-05-20T00:00:00Z"),
      project(PROJECT_1, "2026-05-16T00:00:00Z"),
      project(PROJECT_3, "2026-05-16T00:00:00Z"),
    ];

    ws.recordProjectsActivityLocally([PROJECT_1, PROJECT_3], "2026-05-25T12:00:00.000Z");

    expect(ws.projects.list.map((p) => p.id)).toEqual([PROJECT_1, PROJECT_3, PROJECT_2]);
    expect(ws.projectActivityOverrides[PROJECT_1]).toBe("2026-05-25T12:00:00.000Z");
    expect(ws.projectActivityOverrides[PROJECT_3]).toBe("2026-05-25T12:00:00.000Z");
  });

  it("ignores unknown project ids", async () => {
    const ws = await loadWorkspaceState();
    const known = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [known];

    ws.recordProjectsActivityLocally(
      ["00000000-0000-7000-8000-00000000dead"],
      "2026-05-25T12:00:00.000Z",
    );

    expect(ws.projects.list).toEqual([known]);
    expect(ws.projectActivityOverrides["00000000-0000-7000-8000-00000000dead"]).toBeUndefined();
  });

  it("keeps local activity overrides when the backend project registry refreshes", async () => {
    const ws = await loadWorkspaceState();
    const staleBackground = project(PROJECT_1, "2026-05-16T00:00:00Z");
    const foreground = project(PROJECT_2, "2026-05-20T00:00:00Z");
    ws.projects.list = [foreground, staleBackground];
    ws.recordProjectsActivityLocally([PROJECT_1], "2026-05-25T12:00:00.000Z");
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "workspace_status") {
        return { persistable: true };
      }
      if (cmd === "list_projects") {
        return [foreground, staleBackground];
      }
      return undefined;
    });

    await ws.loadWorkspace();

    expect(ws.projects.list[0]).toMatchObject({
      id: PROJECT_1,
      last_activity: "2026-05-25T12:00:00.000Z",
    });
  });

  it("lets fresher backend activity win over an older local override", async () => {
    const ws = await loadWorkspaceState();
    const background = project(PROJECT_1, "2026-05-16T00:00:00Z");
    const foreground = project(PROJECT_2, "2026-05-20T00:00:00Z");
    const fresherBackground = project(PROJECT_1, "2026-05-30T12:00:00Z");
    ws.projects.list = [foreground, background];
    ws.recordProjectsActivityLocally([PROJECT_1], "2026-05-25T12:00:00.000Z");
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "workspace_status") {
        return { persistable: true };
      }
      if (cmd === "list_projects") {
        return [foreground, fresherBackground];
      }
      return undefined;
    });

    await ws.loadWorkspace();

    expect(ws.projects.list[0]).toMatchObject({
      id: PROJECT_1,
      last_activity: "2026-05-30T12:00:00Z",
    });
  });

  it("preserves observer-stamped activity when the backend project registry refreshes", async () => {
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const staleBackground = project(PROJECT_1, "2026-05-16T00:00:00Z");
    const foreground = project(PROJECT_2, "2026-05-20T00:00:00Z");
    ws.projects.list = [foreground, staleBackground];
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a];
    await state.registerAgent(a);
    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", staleBackground.last_activity);
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();
    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "workspace_status") {
        return { persistable: true };
      }
      if (cmd === "list_projects") {
        return [foreground, staleBackground];
      }
      return undefined;
    });

    await ws.loadWorkspace();

    expect(ws.projects.list[0]).toMatchObject({
      id: PROJECT_1,
      last_activity: "2026-05-25T12:00:00.000Z",
    });
  });

  it("records activity when any agent's live work ends even if the project stays busy", async () => {
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p];
    const agentA = agent(AGENT_1, PROJECT_1);
    const agentB = agent(AGENT_2, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [agentA, agentB];
    await state.registerAgent(agentA);
    await state.registerAgent(agentB);
    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", p.last_activity);
    state.dispatchUserTurn(AGENT_2, "user-2", "go", [], "send-2", p.last_activity);
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();

    expect(ws.projectActivityOverrides[PROJECT_1]).toBe("2026-05-25T12:00:00.000Z");
    expect(ws.projects.list[0]).toMatchObject({
      id: PROJECT_1,
      last_activity: "2026-05-25T12:00:00.000Z",
    });
    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBeUndefined();
  });

  it("retains the error text on the conversation state when hydration fails", async () => {
    const ws = await loadWorkspaceState();
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") throw new Error("journal read failed");
      return undefined;
    });
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});

    await ws.hydrateProject(PROJECT_1);

    expect(ws.conversations[PROJECT_1]?.status).toBe("failed");
    expect(ws.conversations[PROJECT_1]?.error).toBe("journal read failed");
    warnSpy.mockRestore();
  });

  it("is sticky on failure; retryProjectHydration clears the guard and re-runs", async () => {
    const ws = await loadWorkspaceState();
    let calls = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") {
        calls += 1;
        throw new Error("still broken");
      }
      return undefined;
    });
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});

    await ws.hydrateProject(PROJECT_1);
    // Second call is a no-op — the per-project guard is sticky across failure.
    await ws.hydrateProject(PROJECT_1);
    expect(calls).toBe(1);

    // Retry clears the guard so the load actually re-runs.
    await ws.retryProjectHydration(PROJECT_1);
    expect(calls).toBe(2);
    expect(ws.conversations[PROJECT_1]?.status).toBe("failed");
    warnSpy.mockRestore();
  });

  it("ignores a concurrent project retry while one is already in flight", async () => {
    const ws = await loadWorkspaceState();
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") throw new Error("boom");
      return undefined;
    });
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});
    await ws.hydrateProject(PROJECT_1);
    expect(ws.conversations[PROJECT_1]?.status).toBe("failed");

    // Slow success; fire two retries before it resolves. The second must see
    // the in-flight "loading" status and no-op — `hydrateProject` feeds agent
    // turns through the per-agent append-merge, so a second concurrent run
    // would duplicate them.
    let resolveLoad: (v: unknown) => void = () => {};
    invokeMock.mockImplementation((cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") {
        return new Promise((r) => {
          resolveLoad = r;
        });
      }
      return Promise.resolve(undefined);
    });
    const p1 = ws.retryProjectHydration(PROJECT_1);
    const p2 = ws.retryProjectHydration(PROJECT_1);
    // `hydrateProject` now fetches the freshness fingerprint before the load, so
    // wait until the (single) retry actually reaches `load_project_conversation`
    // before resolving it. p2 is guarded out, so the count settles at 2.
    await vi.waitFor(() =>
      expect(
        invokeMock.mock.calls.filter((c) => c[0] === "load_project_conversation"),
      ).toHaveLength(2),
    );
    resolveLoad({ items: [], agents: [] });
    await Promise.all([p1, p2]);

    const convoCalls = invokeMock.mock.calls.filter((c) => c[0] === "load_project_conversation");
    // Initial failed load + exactly one retry load = 2 (not 3).
    expect(convoCalls).toHaveLength(2);
    expect(ws.conversations[PROJECT_1]?.status).toBe("complete");
    warnSpy.mockRestore();
  });

  it("retry that succeeds clears the failed state and applies the overlay", async () => {
    const ws = await loadWorkspaceState();
    let attempt = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") {
        attempt += 1;
        if (attempt === 1) throw new Error("boom");
        return { items: [], agents: [] };
      }
      return undefined;
    });
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});

    await ws.hydrateProject(PROJECT_1);
    expect(ws.conversations[PROJECT_1]?.status).toBe("failed");

    await ws.retryProjectHydration(PROJECT_1);
    expect(ws.conversations[PROJECT_1]?.status).toBe("complete");
    expect(ws.conversations[PROJECT_1]?.error).toBeUndefined();
    warnSpy.mockRestore();
  });
});

describe("project preference lifecycle", () => {
  it("clears project layout preferences after permanent deletion", async () => {
    const ws = await loadWorkspaceState();
    const layoutStore = await import("$lib/layout.svelte");
    ws.projects.list = [project(PROJECT_1, "2026-05-16T00:00:00Z")];
    layoutStore.layout.setRightSidebarMode(PROJECT_1, "pins");
    layoutStore.layout.setPinsSortMode(PROJECT_1, "message_at");
    invokeMock.mockResolvedValue(undefined);

    await ws.deleteProject(PROJECT_1);

    expect(layoutStore.layout.rightSidebarModeFor(PROJECT_1)).toBe("agents");
    expect(layoutStore.layout.pinsSortModeFor(PROJECT_1)).toBe("pinned_at");
  });

  it("shares one in-flight deletion per project", async () => {
    const ws = await loadWorkspaceState();
    ws.projects.list = [project(PROJECT_1, "2026-05-16T00:00:00Z")];
    let resolveDelete!: () => void;
    invokeMock.mockImplementation(async (cmd) =>
      cmd === "delete_project"
        ? new Promise<void>((resolve) => {
            resolveDelete = resolve;
          })
        : undefined,
    );

    const first = ws.deleteProject(PROJECT_1);
    const second = ws.deleteProject(PROJECT_1);

    expect(second).toBe(first);
    expect(ws.projectDeletions.pending[PROJECT_1]).toBe(true);
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "delete_project")).toHaveLength(1);

    resolveDelete();
    await Promise.all([first, second]);
    expect(ws.projectDeletions.pending[PROJECT_1]).toBeUndefined();
  });

  it("retains and dismisses a project-scoped deletion failure", async () => {
    const ws = await loadWorkspaceState();
    ws.projects.list = [project(PROJECT_1, "2026-05-16T00:00:00Z")];
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === "delete_project") throw new Error("disk busy");
      return undefined;
    });

    await expect(ws.deleteProject(PROJECT_1)).rejects.toThrow("disk busy");
    expect(ws.projectDeletions.pending[PROJECT_1]).toBeUndefined();
    expect(ws.projectDeletions.errors[PROJECT_1]).toBe("disk busy");

    ws.dismissProjectDeletionError(PROJECT_1);
    expect(ws.projectDeletions.errors[PROJECT_1]).toBeUndefined();
  });
});

describe("activation failure classification", () => {
  it.each([
    ["project_not_loaded", "project_not_loaded"],
    ["project_locked", "project_locked"],
    ["future_failure", "other"],
  ] as const)("maps %s to the safe frontend kind %s", async (wireType, expectedType) => {
    const ws = await loadWorkspaceState();
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === "open_project") throw { type: wireType, message: "activation failed" };
      return undefined;
    });

    expect(await ws.activateProject(PROJECT_1)).toBe("failed");
    expect(ws.selection.activationFailure).toEqual({
      type: expectedType,
      message: "activation failed",
    });
  });
});

describe("project staleness refresh", () => {
  function fp(
    agentId: string,
    refreshCapable: boolean,
    modifiedAt: string | null,
    byteLen = 100,
  ): AgentSessionFingerprint {
    return {
      agent_id: agentId,
      refresh_capable: refreshCapable,
      fingerprint:
        modifiedAt === null
          ? null
          : { source_path: `/s/${agentId}.jsonl`, modified_at: modifiedAt, byte_len: byteLen },
    };
  }

  function agentTurnItem(
    turnId: string,
    hydrationKey: string,
    startedAt: string,
    sendId?: string,
    model?: string,
    effort?: string,
  ): ConversationItem {
    return {
      kind: "agent_turn",
      turn_id: turnId,
      agent_id: AGENT_1,
      send_id: sendId ?? null,
      started_at: startedAt,
      ended_at: startedAt,
      status: "complete",
      items: [{ item_kind: "text", kind: "text", text: "hi" }],
      model: model ?? null,
      effort: effort ?? null,
      hydration_key: hydrationKey,
    };
  }

  function userMessageItem(sendId: string, text: string, at: string): ConversationItem {
    return { kind: "user_message", id: sendId, send_id: sendId, agent_ids: [AGENT_1], text, at };
  }

  function hasUserMessage(
    ws: { conversations: Record<string, { items: ConversationItem[] }> },
    sendId: string,
  ): boolean {
    return (ws.conversations[PROJECT_1]?.items ?? []).some(
      (i) => i.kind === "user_message" && i.send_id === sendId,
    );
  }

  function convo(items: ConversationItem[]): ProjectConversation {
    return {
      items,
      agents: [
        { agent_id: AGENT_1, meta: null, last_rate_limit: null, warnings: [], load_error: null },
      ],
    };
  }

  // Stateful fake backend the tests mutate between activations.
  let fingerprints: AgentSessionFingerprint[] = [];
  let conversation: ProjectConversation = { items: [], agents: [] };
  let loadCount = 0;

  function installBackend(roster: AgentRecord[]): void {
    loadCount = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      switch (cmd) {
        case "open_project":
          return { id: PROJECT_1, name: "p", created_at: "2026-05-16T00:00:00Z" };
        case "list_agents":
          return roster;
        case "set_active_project":
          return undefined;
        case "project_session_fingerprints":
          return fingerprints;
        case "load_project_conversation":
          loadCount += 1;
          return conversation;
        default:
          return undefined;
      }
    });
  }

  function agentKeys(state: { transcripts: Record<string, unknown> }): (string | undefined)[] {
    const turns = (state.transcripts as Record<string, import("./types").Turn[]>)[AGENT_1] ?? [];
    return turns.map((t) => (t.role === "agent" ? t.hydration_key : undefined)).filter(Boolean);
  }

  it("carries each agent's last context breakdown and its age through project hydration", async () => {
    // Reopening a project is the *only* way a report gets back on screen after
    // a restart, and this is the seam it crosses. The markers themselves are
    // routed to the project overlay and never reach a per-agent turn list, so
    // if this field is dropped here the panel is empty on every reopen with no
    // other symptom.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend([agent(AGENT_1, PROJECT_1)]);
    conversation = {
      items: [],
      agents: [
        {
          agent_id: AGENT_1,
          meta: null,
          last_rate_limit: null,
          last_context_report: {
            model: "claude-fable-5-1",
            total_tokens: 25_081,
            max_tokens: 1_000_000,
            raw: "## Context Usage",
          },
          last_context_report_at: "2026-09-18T15:48:31Z",
          warnings: [],
          load_error: null,
        },
      ],
    };

    expect(await ws.activateProject(PROJECT_1)).toBe("activated");
    await vi.waitFor(() =>
      expect(state.runtimes[AGENT_1]?.last_context_report_at).toBe("2026-09-18T15:48:31Z"),
    );
    expect(state.runtimes[AGENT_1]?.last_context_report?.max_tokens).toBe(1_000_000);
  });

  it("carries each agent's inventory capture time through project hydration", async () => {
    // The project-scoped path enumerates the per-agent meta fields by hand
    // when it feeds `applyAgentHydrate`, so a field the backend adds reaches
    // the runtime only if it is named there too. Same seam, other caller.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend([agent(AGENT_1, PROJECT_1)]);
    conversation = {
      items: [],
      agents: [
        {
          agent_id: AGENT_1,
          meta: {
            model: "claude-fable-5-1",
            harness_version: "",
            inventory: { mcp_servers: [{ name: "gmail", status: "needs-auth" }] },
          },
          last_rate_limit: null,
          meta_as_of: "2026-09-17T12:00:00Z",
          warnings: [],
          load_error: null,
        },
      ],
    };

    expect(await ws.activateProject(PROJECT_1)).toBe("activated");
    await vi.waitFor(() =>
      expect(state.runtimes[AGENT_1]?.meta_as_of).toBe("2026-09-17T12:00:00Z"),
    );
    expect(state.runtimes[AGENT_1]?.meta?.inventory.mcp_servers).toEqual([
      { name: "gmail", status: "needs-auth" },
    ]);
  });

  it("carries the rate-limit model onto the window a restored reading delivers", async () => {
    const ws = await loadWorkspaceState();
    const usage = await import("./harnessUsage.svelte");
    installBackend([agent(AGENT_1, PROJECT_1)]);
    conversation = {
      items: [],
      agents: [
        {
          agent_id: AGENT_1,
          meta: null,
          last_rate_limit: {
            unifiedWindows: {
              seven_day_overage_included: { utilization: 0.79, resetsAt: 1_800_000_000 },
            },
          },
          last_rate_limit_model: "claude-fable-5-1",
          last_rate_limit_as_of: "2026-09-17T12:00:00Z",
          warnings: [],
          load_error: null,
        },
      ],
    };

    await ws.activateProject(PROJECT_1);

    await vi.waitFor(() =>
      expect(usage.harnessUsage.claude_code?.windows?.seven_day_overage_included?.model).toBe(
        "claude-fable-5-1",
      ),
    );
    // **No contributing turn**, unlike a live reading. A restored window
    // describes a turn that has already ended, so no live turn can claim to have
    // measured it and none may name it.
    expect(
      usage.harnessUsage.claude_code?.windows?.seven_day_overage_included?.turn_id,
    ).toBeUndefined();
  });

  it("does not restore a Codex reading from the rollout snapshot", async () => {
    // The restored shape is the one-unnamed-bucket payload the account read
    // replaces, so it would put the old shape back on screen at project open.
    // The backend no longer sends one; this pins the frontend's own capability
    // gate, so a harness that starts reporting a rollout reading again can't
    // reach the store without that decision being made deliberately.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const usage = await import("./harnessUsage.svelte");
    installBackend([{ ...agent(AGENT_1, PROJECT_1), harness: "codex" }]);
    conversation = {
      items: [],
      agents: [
        {
          agent_id: AGENT_1,
          meta: null,
          last_rate_limit: { primary: { used_percent: 93, resets_at: 1_800_000_000 } },
          last_rate_limit_as_of: "2026-09-17T12:00:00Z",
          warnings: [],
          load_error: null,
        },
      ],
    };

    await ws.activateProject(PROJECT_1);

    await vi.waitFor(() => expect(ws.conversations[PROJECT_1]?.status).toBe("complete"));
    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("complete");
    expect(usage.harnessUsage.codex).toBeUndefined();
  });

  it("keeps a live inventory that lands before the project read resolves, with no age", async () => {
    // Ordering race: the hydrate fills meta only where absent, so a live
    // `session_meta` that arrives first wins, and the saved snapshot's capture
    // time must not be stamped onto it. An "as of" on a live inventory would
    // age it past the staleness threshold.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend([agent(AGENT_1, PROJECT_1)]);
    const backend = invokeMock.getMockImplementation()!;
    const read = deferred<ProjectConversation>();
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) =>
      cmd === "load_project_conversation" ? await read.promise : await backend(cmd, args),
    );

    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("load_project_conversation", expect.anything()),
    );
    fireTo(`agent:${AGENT_1}`, {
      type: "session_meta",
      agent_id: AGENT_1,
      model: "claude-fable-5-1",
      harness_version: "2.1.274",
      inventory: { mcp_servers: [{ name: "gmail", status: "connected" }] },
      raw: {},
    });
    read.resolve({
      items: [],
      agents: [
        {
          agent_id: AGENT_1,
          meta: {
            model: "claude-fable-5-1",
            harness_version: "",
            inventory: { mcp_servers: [{ name: "gmail", status: "needs-auth" }] },
          },
          last_rate_limit: null,
          meta_as_of: "2026-09-17T12:00:00Z",
          warnings: [],
          load_error: null,
        },
      ],
    });

    await vi.waitFor(() => expect(ws.conversations[PROJECT_1]?.status).toBe("complete"));
    expect(state.runtimes[AGENT_1]?.meta?.inventory.mcp_servers).toEqual([
      { name: "gmail", status: "connected" },
    ]);
    expect(state.runtimes[AGENT_1]?.meta_as_of).toBeNull();
  });

  it("does not promote an agent's parse warnings onto its runtime", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend([agent(AGENT_1, PROJECT_1)]);
    conversation = {
      items: [],
      agents: [
        {
          agent_id: AGENT_1,
          meta: null,
          last_rate_limit: null,
          warnings: Array.from({ length: 500 }, (_, index) => ({
            line_number: index + 1,
            reason: `aggregate warning ${index + 1}`,
          })),
          load_error: null,
        },
      ],
    };

    await ws.activateProject(PROJECT_1);

    await vi.waitFor(() => expect(ws.conversations[PROJECT_1]?.status).toBe("complete"));
    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("complete");
    expect(state.runtimes[AGENT_1]).not.toHaveProperty("parse_warnings");
  });

  it("re-reads on reactivation when a refresh-capable file advanced; the new turn appears exactly once", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend([agent(AGENT_1, PROJECT_1)]); // claude_code → refresh-capable

    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:00:00Z", 100)];
    conversation = convo([agentTurnItem("t1", "K1", "2026-05-20T00:00:01Z")]);
    expect(await ws.activateProject(PROJECT_1)).toBe("activated");
    await vi.waitFor(() => {
      expect(ws.conversations[PROJECT_1]?.status).toBe("complete");
      expect(state.transcripts[AGENT_1]?.length).toBe(1);
    });
    expect(loadCount).toBe(1);

    // The session file grew (a TUI-continued turn). Reactivate.
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:05:00Z", 250)];
    conversation = convo([
      agentTurnItem("t1-reparse", "K1", "2026-05-20T00:00:01Z"),
      agentTurnItem("t2", "K2", "2026-05-20T00:06:00Z"),
    ]);
    expect(await ws.activateProject(PROJECT_1)).toBe("activated");

    expect(loadCount).toBe(2); // a re-read happened
    expect(state.transcripts[AGENT_1]?.length).toBe(2); // K1 deduped, K2 added — no dup
    expect(agentKeys(state).sort()).toEqual(["K1", "K2"]);
  });

  it("carries per-turn model/effort from agent_turn through the regroup", async () => {
    // The project-conversation regroup is hand-built (LoadedTurn assembled field
    // by field); a field not copied there is silently dropped — which is exactly
    // how the footer's model went missing on restart. Guards the frontend half of
    // that boundary (the Rust half is guarded in commands.rs).
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend([agent(AGENT_1, PROJECT_1)]);
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:00:00Z", 100)];
    conversation = convo([
      agentTurnItem("t1", "K1", "2026-05-20T00:00:01Z", undefined, "claude-opus-4-8", "high"),
    ]);

    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(state.transcripts[AGENT_1]?.length).toBe(1));

    const turn = state.transcripts[AGENT_1]![0]!;
    expect(turn.role).toBe("agent");
    if (turn.role === "agent") {
      expect(turn.model).toBe("claude-opus-4-8");
      expect(turn.effort).toBe("high");
    }
  });

  it("does NOT re-read when the fingerprint is unchanged", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend([agent(AGENT_1, PROJECT_1)]);
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:00:00Z", 100)];
    conversation = convo([agentTurnItem("t1", "K1", "2026-05-20T00:00:01Z")]);

    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(state.transcripts[AGENT_1]?.length).toBe(1));
    expect(loadCount).toBe(1);

    // Same fingerprint → reactivation must NOT call load_project_conversation.
    expect(await ws.activateProject(PROJECT_1)).toBe("activated");
    expect(loadCount).toBe(1);
  });

  it("never refreshes a non-refresh-capable agent, even if its file changed", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const codex = agent(AGENT_1, PROJECT_1);
    codex.harness = "codex";
    installBackend([codex]);
    // Backend reports refresh_capable:false (and never stats the file).
    fingerprints = [fp(AGENT_1, false, null)];
    conversation = convo([agentTurnItem("t1", "K1", "2026-05-20T00:00:01Z")]);

    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(state.transcripts[AGENT_1]?.length).toBe(1));
    expect(loadCount).toBe(1);

    // Even a (defensively) "changed" fingerprint must not trigger a re-read for a
    // non-refresh-capable harness.
    fingerprints = [fp(AGENT_1, false, "2026-05-20T00:05:00Z", 999)];
    expect(await ws.activateProject(PROJECT_1)).toBe("activated");
    expect(loadCount).toBe(1);
  });

  it("still picks up an agent's outside turns on switch-back after a fork's reread", async () => {
    // The fork's reread captures every agent's file but merges only the fork.
    // Had it saved the Claude agent's newer file as seen, the switch-back below
    // would skip the turn the user ran in a terminal.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const panes = await import("$lib/state/transcriptPanes.svelte");
    panes._testing.reset();
    const FORK = "00000000-0000-7000-8000-0000000000c1";
    const codexParent: AgentRecord = {
      ...agent(AGENT_2, PROJECT_1),
      harness: "codex",
      session_locator: { codex: { thread_id: "thread-b", partition_date: "2026-10-11" } },
    };
    installBackend([agent(AGENT_1, PROJECT_1), codexParent]);
    const backend = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) =>
      cmd === "fork_agent"
        ? { ...codexParent, id: FORK, name: "cx-fork" }
        : await backend(cmd, args),
    );
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:00:00Z", 100), fp(AGENT_2, false, null)];
    conversation = convo([agentTurnItem("t1", "K1", "2026-05-20T00:00:01Z")]);
    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(state.transcripts[AGENT_1]?.length).toBe(1));

    // The user continues the Claude agent in a terminal, then forks the Codex one.
    fingerprints = [
      fp(AGENT_1, true, "2026-05-20T00:05:00Z", 250),
      fp(AGENT_2, false, null),
      fp(FORK, false, null),
    ];
    conversation = convo([
      agentTurnItem("t1-reparse", "K1", "2026-05-20T00:00:01Z"),
      agentTurnItem("t2", "K2", "2026-05-20T00:06:00Z"),
    ]);
    await ws.forkAgentWithoutSending(AGENT_2);
    await vi.waitFor(() => expect(state.runtimes[FORK]?.hydration_status).toBe("complete"));
    expect(agentKeys(state)).toEqual(["K1"]);

    expect(await ws.activateProject(PROJECT_1)).toBe("activated");

    expect(agentKeys(state).sort()).toEqual(["K1", "K2"]);
  });

  it("preserves a live in-flight turn across a refresh", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend([agent(AGENT_1, PROJECT_1)]);
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:00:00Z", 100)];
    conversation = convo([agentTurnItem("t1", "K1", "2026-05-20T00:00:01Z")]);
    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(state.transcripts[AGENT_1]?.length).toBe(1));

    // A live streaming turn arrives (no hydration_key yet — keyed by turn_id).
    state.transcripts[AGENT_1] = [
      ...(state.transcripts[AGENT_1] ?? []),
      {
        role: "agent",
        turn_id: "live-1",
        agent_id: AGENT_1,
        started_at: "2026-05-20T00:07:00Z",
        status: "streaming",
        items: [],
      },
    ];

    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:05:00Z", 250)];
    conversation = convo([
      agentTurnItem("t1-reparse", "K1", "2026-05-20T00:00:01Z"),
      agentTurnItem("t2", "K2", "2026-05-20T00:06:00Z"),
    ]);
    await ws.activateProject(PROJECT_1);

    const live = (state.transcripts[AGENT_1] ?? []).find((t) => t.turn_id === "live-1");
    expect(live).toBeDefined();
    expect(live?.role === "agent" && live.status).toBe("streaming");
    // The new disk turn appeared exactly once, alongside the preserved live turn.
    expect(agentKeys(state).sort()).toEqual(["K1", "K2"]);
  });

  it("preserves a historical journaled prompt across refresh (overlay not over-filtered)", async () => {
    const ws = await loadWorkspaceState();
    installBackend([agent(AGENT_1, PROJECT_1)]);
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:00:00Z", 100)];
    // A journaled send: its prompt is an overlay user_message; its reply is a
    // slice agent_turn carrying the SAME send_id (the journal join stamps it).
    conversation = convo([
      userMessageItem("send-H", "historical prompt", "2026-05-20T00:00:00Z"),
      agentTurnItem("t1", "K1", "2026-05-20T00:00:01Z", "send-H"),
    ]);
    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(ws.conversations[PROJECT_1]?.status).toBe("complete"));
    expect(hasUserMessage(ws, "send-H")).toBe(true);

    // Refresh (file grew). The historical agent turn's send_id must NOT cause the
    // historical user_message to be dropped from the overlay.
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:05:00Z", 250)];
    conversation = convo([
      userMessageItem("send-H", "historical prompt", "2026-05-20T00:00:00Z"),
      agentTurnItem("t1-reparse", "K1", "2026-05-20T00:00:01Z", "send-H"),
      agentTurnItem("t2", "K2", "2026-05-20T00:06:00Z"),
    ]);
    await ws.activateProject(PROJECT_1);

    expect(hasUserMessage(ws, "send-H")).toBe(true);
  });

  it("suppresses a this-session send's user_message from the overlay on refresh", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend([agent(AGENT_1, PROJECT_1)]);
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:00:00Z", 100)];
    conversation = convo([]);
    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(ws.conversations[PROJECT_1]?.status).toBe("complete"));

    // Dispatch a send THIS session → a user turn lands in the slice with send_id.
    state.dispatchUserTurn(AGENT_1, "u-live", "hi there", [], "send-L", "2026-05-20T00:03:00Z");

    // The re-read journal now also carries that send. After refresh, the overlay
    // must NOT contain its user_message — it renders from the live slice instead.
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:05:00Z", 250)];
    conversation = convo([
      userMessageItem("send-L", "hi there", "2026-05-20T00:03:00Z"),
      agentTurnItem("t-live", "K-live", "2026-05-20T00:04:00Z", "send-L"),
    ]);
    await ws.activateProject(PROJECT_1);

    expect(hasUserMessage(ws, "send-L")).toBe(false);
  });

  it("keeps the loaded conversation intact when a refresh re-read fails", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend([agent(AGENT_1, PROJECT_1)]);
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:00:00Z", 100)];
    conversation = convo([
      userMessageItem("send-H", "hello", "2026-05-20T00:00:00Z"),
      agentTurnItem("t1", "K1", "2026-05-20T00:00:01Z", "send-H"),
    ]);
    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(ws.conversations[PROJECT_1]?.status).toBe("complete"));
    const itemsBefore = ws.conversations[PROJECT_1]?.items.length;

    // Refresh: fingerprint advanced, but the re-read now throws (transient).
    fingerprints = [fp(AGENT_1, true, "2026-05-20T00:05:00Z", 250)];
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      switch (cmd) {
        case "open_project":
          return { id: PROJECT_1, name: "p", created_at: "2026-05-16T00:00:00Z" };
        case "list_agents":
          return [agent(AGENT_1, PROJECT_1)];
        case "set_active_project":
          return undefined;
        case "project_session_fingerprints":
          return fingerprints;
        case "load_project_conversation":
          throw new Error("transient re-read failure");
        default:
          return undefined;
      }
    });
    expect(await ws.activateProject(PROJECT_1)).toBe("activated");

    // The known-good view survives a failed best-effort refresh.
    expect(ws.conversations[PROJECT_1]?.status).toBe("complete");
    expect(ws.conversations[PROJECT_1]?.items.length).toBe(itemsBefore);
    expect(ws.conversations[PROJECT_1]?.error).toBeUndefined();
    expect(hasUserMessage(ws, "send-H")).toBe(true);
    warnSpy.mockRestore();

    // The baseline was left unchanged, so the next switch-back retries and succeeds.
    installBackend([agent(AGENT_1, PROJECT_1)]);
    conversation = convo([
      userMessageItem("send-H", "hello", "2026-05-20T00:00:00Z"),
      agentTurnItem("t1", "K1", "2026-05-20T00:00:01Z", "send-H"),
      agentTurnItem("t2", "K2", "2026-05-20T00:06:00Z"),
    ]);
    await ws.activateProject(PROJECT_1);
    expect(loadCount).toBe(1); // installBackend reset the counter; the retry re-read ran once
    expect(state.transcripts[AGENT_1]?.length).toBe(2);
  });
});

describe("agent selection", () => {
  it("setAgentSelection sends the changed parts and reconciles the roster", async () => {
    const ws = await loadWorkspaceState();
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a, agent(AGENT_2, PROJECT_1)];
    const updated: AgentRecord = {
      ...a,
      model: "opus",
      effort: "high",
      model_choices: ["opus", "sonnet"],
      effort_choices: ["high", "medium"],
    };
    invokeMock.mockImplementation(async (cmd) =>
      cmd === "set_agent_selection" ? updated : undefined,
    );

    await ws.setAgentSelection(AGENT_1, { model: "opus" });

    expect(invokeMock).toHaveBeenCalledWith("set_agent_selection", {
      agentId: AGENT_1,
      changes: { model: "opus" },
    });
    expect(ws.agentsByProject[PROJECT_1]?.find((r) => r.id === AGENT_1)).toEqual(updated);
    expect(ws.agentsByProject[PROJECT_1]?.find((r) => r.id === AGENT_2)?.model).toBeNull();
  });
});

describe("agent reorder", () => {
  const AGENT_3 = "00000000-0000-7000-8000-00000000000c";

  it("applies the new order optimistically, then reconciles with the backend reply", async () => {
    const ws = await loadWorkspaceState();
    const a = agent(AGENT_1, PROJECT_1);
    const b = agent(AGENT_2, PROJECT_1);
    const c = agent(AGENT_3, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a, b, c];

    let resolveBackend!: (records: AgentRecord[]) => void;
    invokeMock.mockImplementation(async (cmd) =>
      cmd === "reorder_agents"
        ? new Promise<AgentRecord[]>((r) => {
            resolveBackend = r;
          })
        : undefined,
    );

    const call = ws.reorderAgents(PROJECT_1, [c.id, a.id, b.id]);
    // Optimistic: the roster reorders before the backend replies.
    expect(ws.agentsByProject[PROJECT_1]?.map((r) => r.id)).toEqual([c.id, a.id, b.id]);

    resolveBackend([c, a, b]);
    await call;
    expect(invokeMock).toHaveBeenCalledWith("reorder_agents", {
      projectId: PROJECT_1,
      agentIds: [c.id, a.id, b.id],
    });
    expect(ws.agentsByProject[PROJECT_1]?.map((r) => r.id)).toEqual([c.id, a.id, b.id]);
  });

  it("reverts to the previous order and rethrows when the backend rejects", async () => {
    const ws = await loadWorkspaceState();
    const a = agent(AGENT_1, PROJECT_1);
    const b = agent(AGENT_2, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a, b];
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === "reorder_agents") throw new Error("roster changed");
      return undefined;
    });

    await expect(ws.reorderAgents(PROJECT_1, [b.id, a.id])).rejects.toThrow("roster changed");
    expect(ws.agentsByProject[PROJECT_1]?.map((r) => r.id)).toEqual([a.id, b.id]);
  });

  it("is a no-op for a project with no loaded roster", async () => {
    const ws = await loadWorkspaceState();
    await ws.reorderAgents(PROJECT_1, [AGENT_1]);
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("drops a concurrent reorder for the same project and makes only one backend call", async () => {
    const ws = await loadWorkspaceState();
    const a = agent(AGENT_1, PROJECT_1);
    const b = agent(AGENT_2, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a, b];

    let resolveFirst!: (records: AgentRecord[]) => void;
    invokeMock.mockImplementation(async (cmd) =>
      cmd === "reorder_agents"
        ? new Promise<AgentRecord[]>((r) => {
            resolveFirst = r;
          })
        : undefined,
    );

    // First call: in-flight.
    const first = ws.reorderAgents(PROJECT_1, [b.id, a.id]);
    // Optimistic order applied.
    expect(ws.agentsByProject[PROJECT_1]?.map((r) => r.id)).toEqual([b.id, a.id]);

    // Second call: dropped while first is still in-flight.
    await ws.reorderAgents(PROJECT_1, [a.id, b.id]);
    // Optimistic order unchanged (second call was a no-op).
    expect(ws.agentsByProject[PROJECT_1]?.map((r) => r.id)).toEqual([b.id, a.id]);

    resolveFirst([b, a]);
    await first;
    // Only one backend call was made.
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(ws.agentsByProject[PROJECT_1]?.map((r) => r.id)).toEqual([b.id, a.id]);
  });

  it("does not apply the optimistic update for a duplicate-id list", async () => {
    const ws = await loadWorkspaceState();
    const a = agent(AGENT_1, PROJECT_1);
    const b = agent(AGENT_2, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a, b];

    let resolveBackend!: (records: AgentRecord[]) => void;
    invokeMock.mockImplementation(async (cmd) =>
      cmd === "reorder_agents"
        ? new Promise<AgentRecord[]>((r) => {
            resolveBackend = r;
          })
        : undefined,
    );

    // [b.id, b.id] passes the length checks but is not a valid permutation.
    const call = ws.reorderAgents(PROJECT_1, [b.id, b.id]);
    // Roster must not briefly show a duplicate entry while the call is in
    // flight — the optimistic gate is what's under test here. (The real
    // backend would reject the list; either way the store reconciles to a
    // backend-authoritative order on settle.)
    expect(ws.agentsByProject[PROJECT_1]?.map((r) => r.id)).toEqual([a.id, b.id]);

    resolveBackend([a, b]);
    await call;
    expect(ws.agentsByProject[PROJECT_1]?.map((r) => r.id)).toEqual([a.id, b.id]);
  });
});

describe("placing a registered fork", () => {
  const FORK_ID = "00000000-0000-7000-8000-00000000000f";

  // The file's shared `afterEach` doesn't reset pane layout, and these cases
  // assert on placement — without this they'd inherit the previous case's panes
  // and silently stop testing what they claim to.
  beforeEach(async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    panes._testing.reset();
  });

  function forkRecord(projectId: string): AgentRecord {
    return { ...agent(FORK_ID, projectId), name: "agent-a-fork" };
  }

  it("registers, rosters, and gives the branch its own visible pane", async () => {
    const ws = await loadWorkspaceState();
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const parent = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [parent];
    const fork = forkRecord(PROJECT_1);
    invokeMock.mockImplementation(async (cmd) => (cmd === "fork_agent" ? fork : undefined));

    const created = await placeRegisteredFork(parent.id);

    expect(created.id).toBe(FORK_ID);
    expect(invokeMock).toHaveBeenCalledWith("fork_agent", { agentId: parent.id });
    // Rostered, so `lookup_agent` on the immediately-following send resolves it.
    expect(ws.agentsByProject[PROJECT_1]?.map((a) => a.id)).toEqual([parent.id, FORK_ID]);

    // Its own pane, not the parent's: they share history with identical
    // timestamps, so co-paning would render every inherited message twice.
    const rosterIds = [parent.id, FORK_ID];
    const forkPane = panes.paneOfAgent(PROJECT_1, rosterIds, FORK_ID);
    const parentPane = panes.paneOfAgent(PROJECT_1, rosterIds, parent.id);
    expect(forkPane).not.toBeNull();
    expect(forkPane?.id).not.toBe(parentPane?.id);
    // And the parent stayed where it was.
    expect(parentPane?.members).toContain(parent.id);
  });

  it("splits the unified view without hiding any agent it showed", async () => {
    // A fork isn't a layout gesture: the header's "+" keeps only the compose
    // selection in the first pane, but a fork leaves every other agent where it
    // was and only gives the branch a pane of its own.
    const ws = await loadWorkspaceState();
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const parent = agent(AGENT_1, PROJECT_1);
    const codex = { ...agent(AGENT_2, PROJECT_1), harness: "codex" as const };
    const antigravity = {
      ...agent("00000000-0000-7000-8000-00000000000c", PROJECT_1),
      harness: "antigravity" as const,
    };
    ws.agentsByProject[PROJECT_1] = [parent, codex, antigravity];
    const originalRoster = [parent.id, codex.id, antigravity.id];
    expect(panes.layoutFor(PROJECT_1, originalRoster).panes[0]?.members).toEqual(originalRoster);

    const fork = forkRecord(PROJECT_1);
    invokeMock.mockImplementation(async (cmd) => (cmd === "fork_agent" ? fork : undefined));
    await placeRegisteredFork(parent.id);

    const rosterIds = [...originalRoster, FORK_ID];
    const parentPane = panes.paneOfAgent(PROJECT_1, rosterIds, parent.id);
    const forkPane = panes.paneOfAgent(PROJECT_1, rosterIds, FORK_ID);
    expect(parentPane?.members).toEqual(originalRoster);
    expect(forkPane?.members).toEqual([FORK_ID]);
    expect(panes.unassignedAgentIds(PROJECT_1, rosterIds)).toEqual([]);
  });

  it("makes the branch visible when the user is in focus mode", async () => {
    // A fork-send has an immediate result to show. With another pane maximized,
    // placing the branch without revealing it would stream the reply into a
    // pane behind the focused one, with compose now addressed at an agent the
    // user cannot see — "I forked and my message vanished."
    const ws = await loadWorkspaceState();
    const panes = await import("$lib/state/transcriptPanes.svelte");
    const parent = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [parent];
    const parentPane = panes.layoutFor(PROJECT_1, [parent.id]).panes[0];
    panes.maximizePane(PROJECT_1, [parent.id], parentPane!.id);

    const fork = forkRecord(PROJECT_1);
    invokeMock.mockImplementation(async (cmd) => (cmd === "fork_agent" ? fork : undefined));
    await placeRegisteredFork(parent.id);

    const rosterIds = [parent.id, FORK_ID];
    const forkPane = panes.paneOfAgent(PROJECT_1, rosterIds, FORK_ID);
    const layout = panes.layoutFor(PROJECT_1, rosterIds);
    expect(forkPane).not.toBeNull();
    // Focus mode is preserved — the branch *becomes* the focused pane rather
    // than dropping the user out of focus.
    expect(layout.maximized).toBe(forkPane?.id);
    expect(layout.minimized).not.toContain(forkPane?.id);
  });

  it("does not roster or place anything when the fork is refused", async () => {
    const ws = await loadWorkspaceState();
    const parent = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [parent];
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === "fork_agent") throw new Error("alice is working");
      return undefined;
    });

    await expect(placeRegisteredFork(parent.id)).rejects.toThrow("alice is working");

    expect(ws.agentsByProject[PROJECT_1]?.map((a) => a.id)).toEqual([parent.id]);
  });
});

describe("forked-agent inherited-history refresh", () => {
  /// Poll a few microtask/macrotask turns for `predicate`. This file has no
  /// testing-library helpers, and the refresh is fired from an event handler
  /// that awaits an IPC.
  async function until(predicate: () => boolean): Promise<void> {
    for (let i = 0; i < 50; i += 1) {
      if (predicate()) return;
      await tick();
      await new Promise((r) => setTimeout(r, 1));
    }
    expect(predicate()).toBe(true);
  }

  /// Give any fire-and-forget refresh enough turns to land. A bare `tick()`
  /// asserts before an awaited IPC could have completed, which makes a
  /// "did NOT re-read" assertion pass whether or not the guard exists.
  async function settle(): Promise<void> {
    for (let i = 0; i < 20; i += 1) {
      await tick();
      await new Promise((r) => setTimeout(r, 1));
    }
  }

  let turnSeq = 0;
  function fireTurnEnd(agentId: string, status: "completed" | "failed" | "cancelled"): void {
    turnSeq += 1;
    fireTo(`agent:${agentId}`, {
      type: "turn_end",
      turn_id: `turn-${agentId}-${status}-${turnSeq}`,
      outcome: status === "completed" ? { status: "completed" } : { status },
      ended_at: "2026-05-16T00:00:05Z",
    });
  }

  const FORK_ID = "00000000-0000-7000-8000-00000000000f";
  const PARENT_SESSION = "00000000-0000-7000-8000-0000000000aa";

  function forkAgent(): AgentRecord {
    return {
      ...agent(FORK_ID, PROJECT_1),
      name: "agent-a-fork",
      forked_from_session: PARENT_SESSION,
    };
  }

  /// A hydrated project holding `records`, with `load_project_conversation`
  /// call-counted so a test can see whether a refresh actually re-read.
  async function hydratedProjectWith(
    records: AgentRecord[],
  ): Promise<{ ws: Awaited<ReturnType<typeof loadWorkspaceState>>; loads: () => number }> {
    const ws = await loadWorkspaceState();
    let loads = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") {
        loads += 1;
        return { items: [], agents: [] } satisfies ProjectConversation;
      }
      return undefined;
    });
    ws.agentsByProject[PROJECT_1] = records;
    await ws.hydrateProject(PROJECT_1);
    expect(ws.conversations[PROJECT_1]?.status).toBe("complete");
    return { ws, loads: () => loads };
  }

  it("re-reads once when a fork's first turn completes, and not again", async () => {
    // A fork's branch point only exists once its first turn has run, so the
    // inherited history has to be read back afterwards — exactly once.
    const state = await loadAgentState();
    const { ws, loads } = await hydratedProjectWith([agent(AGENT_1, PROJECT_1), forkAgent()]);
    await state.registerAgent(forkAgent());
    ws.installForkHistoryRefresh();
    const before = loads();

    fireTurnEnd(FORK_ID, "completed");
    await until(() => loads() === before + 1);

    // Second completed turn: history is already loaded, so no re-read.
    fireTurnEnd(FORK_ID, "completed");
    await settle();
    expect(loads()).toBe(before + 1);
  });

  it("re-arms after a cancelled or failed first turn", async () => {
    // Outcome is an approximation of "did this turn materialize the branch"
    // — a cancelled first turn can still leave a complete child file, so the
    // shot must not be spent on it.
    const state = await loadAgentState();
    const { ws, loads } = await hydratedProjectWith([agent(AGENT_1, PROJECT_1), forkAgent()]);
    await state.registerAgent(forkAgent());
    ws.installForkHistoryRefresh();
    const before = loads();

    fireTurnEnd(FORK_ID, "cancelled");
    fireTurnEnd(FORK_ID, "failed");
    await settle();
    expect(loads()).toBe(before);

    fireTurnEnd(FORK_ID, "completed");
    await until(() => loads() === before + 1);
  });

  it("marks a new fork as awaiting history and clears it only on a successful load", async () => {
    // The transcript's branch cue reads this. It has to arm at fork *creation*
    // — the branch does not exist until the send that follows — and survive the
    // whole first turn, since that is the interval it exists to explain.
    const state = await loadAgentState();
    const { ws } = await hydratedProjectWith([agent(AGENT_1, PROJECT_1)]);
    await state.registerAgent(agent(AGENT_1, PROJECT_1));
    ws.installForkHistoryRefresh();
    expect(ws.isAwaitingForkHistory(FORK_ID)).toBe(false);

    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "fork_agent") return forkAgent();
      if (cmd === "load_project_conversation")
        return { items: [], agents: [] } satisfies ProjectConversation;
      return undefined;
    });
    await placeRegisteredFork(AGENT_1);
    expect(ws.isAwaitingForkHistory(FORK_ID)).toBe(true);

    // A failed first turn leaves the history still missing — the cue stays.
    fireTurnEnd(FORK_ID, "failed");
    await settle();
    expect(ws.isAwaitingForkHistory(FORK_ID)).toBe(true);

    fireTurnEnd(FORK_ID, "completed");
    await until(() => !ws.isAwaitingForkHistory(FORK_ID));
  });

  /// Open a project whose fingerprint probe reports `fp` for the fork agent.
  async function openProjectWithForkFingerprint(
    fp: { refresh_capable: boolean; fingerprint: unknown } | undefined,
  ): Promise<Awaited<ReturnType<typeof loadWorkspaceState>>> {
    const ws = await loadWorkspaceState();
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation")
        return { items: [], agents: [] } satisfies ProjectConversation;
      if (cmd === "project_session_fingerprints")
        return fp === undefined ? [] : [{ agent_id: FORK_ID, ...fp }];
      return undefined;
    });
    ws.agentsByProject[PROJECT_1] = [agent(AGENT_1, PROJECT_1), forkAgent()];
    await ws.hydrateProject(PROJECT_1);
    return ws;
  }

  it("re-arms the cue on open for a branch whose first turn never materialized", async () => {
    // Fork created, first turn failed, app restarted: no session file, so no
    // inherited history — the cue is as true as it was before the restart, and
    // the next successful turn is what resolves it.
    await loadAgentState();
    const ws = await openProjectWithForkFingerprint({
      refresh_capable: true,
      fingerprint: null,
    });

    expect(ws.isAwaitingForkHistory(FORK_ID)).toBe(true);
  });

  it("does not re-arm the cue for a materialized branch that parsed to no turns", async () => {
    // The trap in judging this by transcript contents: a real session can load
    // with zero agent turns (cancelled after the file was created, a parent
    // holding only a dangling prompt). Its history HAS arrived, and a cue keyed
    // on emptiness would sit there permanently.
    await loadAgentState();
    const ws = await openProjectWithForkFingerprint({
      refresh_capable: true,
      fingerprint: { source_path: "/s.jsonl", modified_at: "2026-05-16T00:00:00Z", byte_len: 10 },
    });

    expect(ws.isAwaitingForkHistory(FORK_ID)).toBe(false);
  });

  it("seeds nothing when the fingerprint probe says nothing", async () => {
    // Unknown must fall to no cue: a missing one is cosmetic, a false permanent
    // one is not.
    await loadAgentState();
    const ws = await openProjectWithForkFingerprint(undefined);

    expect(ws.isAwaitingForkHistory(FORK_ID)).toBe(false);
  });

  it("does not mark a fork carried over from a previous session as awaiting history", async () => {
    // A reopened fork already got its inherited history from the ordinary
    // project load. Arming on the record's `forked_from_session` alone — which
    // stays set forever as lineage — would brand every fork the project has
    // ever held with a cue that never clears.
    const state = await loadAgentState();
    const { ws } = await hydratedProjectWith([agent(AGENT_1, PROJECT_1), forkAgent()]);
    await state.registerAgent(forkAgent());
    ws.installForkHistoryRefresh();

    expect(ws.isAwaitingForkHistory(FORK_ID)).toBe(false);
  });

  it("retries when the refresh fails, instead of recording it as loaded", async () => {
    // `hydrateProject` preserves the previously loaded conversation when a
    // refresh throws — deliberately, so a transient hiccup never blanks a good
    // view. That makes `conversations[id].status` useless as a success signal:
    // it reads "complete" either way. Keying on it marked a fork loaded whose
    // history never arrived, and the one-shot then blocked every retry.
    const state = await loadAgentState();
    const { ws } = await hydratedProjectWith([agent(AGENT_1, PROJECT_1), forkAgent()]);
    await state.registerAgent(forkAgent());
    ws.installForkHistoryRefresh();

    let loads = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") {
        loads += 1;
        if (loads === 1) throw new Error("read failed");
        return { items: [], agents: [] } satisfies ProjectConversation;
      }
      return undefined;
    });

    fireTurnEnd(FORK_ID, "completed");
    await until(() => loads === 1);
    await settle();
    expect(ws.conversations[PROJECT_1]?.status).toBe("complete");

    // The failure must not have consumed the one shot.
    fireTurnEnd(FORK_ID, "completed");
    await until(() => loads === 2);
  });

  it("treats a per-agent parse failure as a failed refresh", async () => {
    // The project load succeeded, but the one agent we were waiting on
    // contributed nothing — that is a fork with no inherited history, not a
    // completed refresh.
    const state = await loadAgentState();
    const { ws } = await hydratedProjectWith([agent(AGENT_1, PROJECT_1), forkAgent()]);
    await state.registerAgent(forkAgent());
    ws.installForkHistoryRefresh();

    let loads = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") {
        loads += 1;
        return {
          items: [],
          agents: [{ agent_id: FORK_ID, load_error: "corrupt sidecar" }],
        } as unknown as ProjectConversation;
      }
      return undefined;
    });

    fireTurnEnd(FORK_ID, "completed");
    await until(() => loads === 1);
    await settle();

    fireTurnEnd(FORK_ID, "completed");
    await until(() => loads === 2);
  });

  it("serializes two branches finishing together without dropping either load", async () => {
    // Both callers clear `hydrationStarted` synchronously before entering
    // `hydrateProject`, so neither sees the other's guard and both used to read
    // concurrently. Coalescing (losers return early) would be worse than the
    // duplicate work: this retries on the fork's OWN next completed turn, which
    // may never come, so a dropped load leaves that branch's history missing
    // behind a banner promising it. The loser must wait and then read.
    const state = await loadAgentState();
    const SECOND_FORK = "00000000-0000-7000-8000-0000000000f2";
    const secondFork: AgentRecord = { ...forkAgent(), id: SECOND_FORK, name: "agent-a-fork-2" };
    const { ws } = await hydratedProjectWith([agent(AGENT_1, PROJECT_1), forkAgent(), secondFork]);
    await state.registerAgent(forkAgent());
    await state.registerAgent(secondFork);
    ws.installForkHistoryRefresh();

    let concurrent = 0;
    let maxConcurrent = 0;
    const filters: (string[] | undefined)[] = [];
    invokeMock.mockImplementation(
      async (cmd: string, args?: Record<string, unknown>): Promise<unknown> => {
        if (cmd === "load_project_conversation") {
          concurrent += 1;
          maxConcurrent = Math.max(maxConcurrent, concurrent);
          filters.push(args === undefined ? undefined : []);
          await new Promise((r) => setTimeout(r, 5));
          concurrent -= 1;
          return { items: [], agents: [] } satisfies ProjectConversation;
        }
        return undefined;
      },
    );

    fireTurnEnd(FORK_ID, "completed");
    fireTurnEnd(SECOND_FORK, "completed");
    await until(() => filters.length === 2);
    await settle();

    // Both branches read — neither was dropped — and never at the same time.
    expect(filters.length).toBe(2);
    expect(maxConcurrent).toBe(1);
  });

  it("keeps a fork visible when its event subscription fails, and never re-forks on retry", async () => {
    // The backend commits the fork before returning, so a subscription failure
    // afterwards is not a failed creation. Treating it as one hid a durable
    // agent: the user retried, got a second fork, and the first appeared out of
    // nowhere on the next restart.
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const parent = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [parent];
    await state.registerAgent(parent);

    let forkCalls = 0;
    listenMock.mockImplementation(async (channel: string) => {
      if (channel === `agent:${FORK_ID}`) throw new Error("channel unavailable");
      return vi.fn();
    });
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "fork_agent") {
        forkCalls += 1;
        return forkAgent();
      }
      return undefined;
    });

    const fork = await placeRegisteredFork(AGENT_1);

    // Committed means visible: rostered, with the failure attached rather than
    // reported as "fork failed".
    expect(fork.id).toBe(FORK_ID);
    expect(ws.agentsByProject[PROJECT_1]?.map((a) => a.id)).toContain(FORK_ID);
    expect(state.runtimes[FORK_ID]?.listener_error).toContain("channel unavailable");

    // Retrying the subscription must not mint a second branch.
    listenMock.mockImplementation(async (name: string, cb) => {
      listeners.set(name, cb);
      return vi.fn();
    });
    await state.retryAgentSubscription(fork);
    expect(forkCalls).toBe(1);
    expect(state.runtimes[FORK_ID]?.listener_error).toBeUndefined();
  });

  it("opens a project when one agent's subscription fails, without taking the rest down", async () => {
    // `ensureProjectLoaded` awaits `Promise.all(agents.map(registerAgent))`, so
    // before the committed-vs-subscribed split a single flaky subscription
    // rejected the whole open and the project surfaced as an activation failure
    // — with every other agent's record having loaded fine. The all-or-nothing
    // semantics is exactly what the split neutralises, and nothing tested it.
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const healthy = agent(AGENT_1, PROJECT_1);
    const broken = { ...agent(AGENT_2, PROJECT_1), name: "agent-b" };
    listenMock.mockImplementation(async (name: string, cb) => {
      if (name === `agent:${AGENT_2}`) throw new Error("channel unavailable");
      listeners.set(name, cb);
      return vi.fn();
    });

    await state.registerAgent(healthy);
    await state.registerAgent(broken);
    ws.agentsByProject[PROJECT_1] = [healthy, broken];

    // Both rostered; only the broken one carries the failure.
    expect(ws.agentsByProject[PROJECT_1]?.map((a) => a.id)).toEqual([AGENT_1, AGENT_2]);
    expect(state.runtimes[AGENT_1]?.listener_error).toBeUndefined();
    expect(state.runtimes[AGENT_2]?.listener_error).toContain("channel unavailable");
  });

  it("never fires for a non-fork agent", async () => {
    const state = await loadAgentState();
    const { ws, loads } = await hydratedProjectWith([agent(AGENT_1, PROJECT_1)]);
    await state.registerAgent(agent(AGENT_1, PROJECT_1));
    ws.installForkHistoryRefresh();
    const before = loads();

    fireTurnEnd(AGENT_1, "completed");
    await settle();
    expect(loads()).toBe(before);
  });
});

describe("eager (Codex) fork inherited history", () => {
  const FORK_A = "00000000-0000-7000-8000-0000000000c1";
  const FORK_B = "00000000-0000-7000-8000-0000000000c2";

  beforeEach(async () => {
    const panes = await import("$lib/state/transcriptPanes.svelte");
    panes._testing.reset();
  });

  function codexAgent(id: string, name: string): AgentRecord {
    return {
      ...agent(id, PROJECT_1),
      name,
      harness: "codex",
      session_locator: {
        codex: { thread_id: `thread-${id.slice(-2)}`, partition_date: "2026-10-11" },
      },
    };
  }

  /// The project as the backend merges it once `forks` exist: each fork's
  /// inherited prompt is an imported user message (no send), and its inherited
  /// reply an agent turn carrying the parent's hydration key.
  function conversationWith(forks: string[]): ProjectConversation {
    return {
      items: forks.flatMap((fork) => [
        {
          kind: "user_message" as const,
          id: `imported-${fork}`,
          send_id: null,
          agent_ids: [fork],
          text: `inherited prompt for ${fork}`,
          at: "2026-05-15T00:00:00Z",
        },
        {
          kind: "agent_turn" as const,
          turn_id: `inherited-reply-${fork}`,
          agent_id: fork,
          send_id: null,
          started_at: "2026-05-15T00:00:01Z",
          ended_at: "2026-05-15T00:00:02Z",
          status: "complete" as const,
          items: [{ item_kind: "text" as const, kind: "text" as const, text: "inherited reply" }],
          hydration_key: "parent-key",
        },
      ]),
      agents: [AGENT_1, ...forks].map((agentId) => ({ agent_id: agentId, warnings: [] })),
    };
  }

  function importedTexts(ws: Awaited<ReturnType<typeof loadWorkspaceState>>): string[] {
    return (ws.conversations[PROJECT_1]?.items ?? [])
      .filter((item) => item.kind === "user_message" && item.send_id == null)
      .map((item) => (item.kind === "user_message" ? item.text : ""));
  }

  /// A hydrated project holding the Codex parent, with the IPC routed by
  /// `respond` and every IPC command recorded in order.
  async function codexProject(respond: (cmd: string, args: unknown) => Promise<unknown>): Promise<{
    ws: Awaited<ReturnType<typeof loadWorkspaceState>>;
    state: Awaited<ReturnType<typeof loadAgentState>>;
    calls: string[];
  }> {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const parent = codexAgent(AGENT_1, "cx");
    const calls: string[] = [];
    let opened = false;
    invokeMock.mockImplementation(async (cmd: string, args: unknown) => {
      if (!opened) {
        return cmd === "load_project_conversation"
          ? ({ items: [], agents: [] } satisfies ProjectConversation)
          : undefined;
      }
      calls.push(cmd);
      return await respond(cmd, args);
    });
    ws.agentsByProject[PROJECT_1] = [parent];
    await state.registerAgent(parent);
    await ws.hydrateProject(PROJECT_1);
    expect(ws.conversations[PROJECT_1]?.status).toBe("complete");
    opened = true;
    return { ws, state, calls };
  }

  it("loads the fork's inherited history before returning, with no pending notice", async () => {
    // Returning only after the read means the compose flow's send comes after
    // it, so the earlier conversation is on screen before the first reply and
    // the read never overlaps the fork's live turn.
    const { ws, state, calls } = await codexProject(async (cmd) => {
      if (cmd === "fork_agent") return codexAgent(FORK_A, "cx-fork");
      if (cmd === "load_project_conversation") return conversationWith([FORK_A]);
      return undefined;
    });

    await placeRegisteredFork(AGENT_1);

    expect(calls).toContain("load_project_conversation");
    expect(ws.isAwaitingForkHistory(FORK_A)).toBe(false);
    expect(importedTexts(ws)).toEqual([`inherited prompt for ${FORK_A}`]);
    expect(state.transcripts[FORK_A]?.length).toBeGreaterThan(0);
  });

  it("shows each inherited message once after overlapping forks and a project refresh", async () => {
    let forks = 0;
    const { ws } = await codexProject(async (cmd) => {
      if (cmd === "fork_agent") {
        forks += 1;
        return forks === 1 ? codexAgent(FORK_A, "cx-fork") : codexAgent(FORK_B, "cx-fork-2");
      }
      if (cmd === "load_project_conversation") return conversationWith([FORK_A, FORK_B]);
      return undefined;
    });

    await Promise.all([placeRegisteredFork(AGENT_1), placeRegisteredFork(AGENT_1)]);
    await ws.retryProjectHydration(PROJECT_1);

    expect(importedTexts(ws).sort()).toEqual(
      [`inherited prompt for ${FORK_A}`, `inherited prompt for ${FORK_B}`].sort(),
    );
    // Replies merge by their stable id across the three reads, so each fork
    // holds its inherited reply exactly once.
    const state = await loadAgentState();
    for (const fork of [FORK_A, FORK_B]) {
      expect(state.transcripts[fork]?.filter((turn) => turn.role === "agent")).toHaveLength(1);
    }
  });

  it("keeps the fork when its history fails to load, and marks it failed", async () => {
    // The fork exists in Codex and in the registry. Failing the whole fork here
    // would leave the compose bar holding the message, and the user's retry
    // would create a second fork.
    const { ws, state } = await codexProject(async (cmd) => {
      if (cmd === "fork_agent") return codexAgent(FORK_A, "cx-fork");
      if (cmd === "load_project_conversation") throw new Error("disk went away");
      return undefined;
    });

    const fork = await placeRegisteredFork(AGENT_1);

    expect(fork.id).toBe(FORK_A);
    expect(ws.agentsByProject[PROJECT_1]?.map((a) => a.id)).toContain(FORK_A);
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("failed");
    expect(state.runtimes[FORK_A]?.hydration_error).toContain("disk went away");
    // The failure display explains the gap. A lazy fork's "earlier
    // conversation is still coming" notice would promise history that no turn
    // of this fork is going to bring, so it must never be armed.
    expect(ws.isAwaitingForkHistory(FORK_A)).toBe(false);
  });

  /// Fire a completed turn end for `agentId`, which drives the automatic
  /// inherited-history reload after a fork's turn.
  function completeTurn(agentId: string): void {
    fireTo(`agent:${agentId}`, {
      type: "turn_end",
      turn_id: `turn-${agentId}-done`,
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:00:05Z",
    });
  }

  async function settled(predicate: () => boolean): Promise<void> {
    for (let i = 0; i < 50; i += 1) {
      if (predicate()) return;
      await tick();
      await new Promise((r) => setTimeout(r, 1));
    }
    expect(predicate()).toBe(true);
  }

  /// Fire the queue-drained signal for `agentId`, which drives the automatic
  /// retry of a Codex fork's failed inherited-history load.
  function goIdle(agentId: string): void {
    fireTo(`agent:${agentId}`, { type: "agent_idle", agent_id: agentId });
  }

  it("clears the failure once a later automatic load succeeds", async () => {
    // The banner and the sidebar line show while an error is stored, so a load
    // that recovers once the fork is idle must take the error away.
    let failing = true;
    const { ws, state } = await codexProject(async (cmd) => {
      if (cmd === "fork_agent") return codexAgent(FORK_A, "cx-fork");
      if (cmd === "load_project_conversation") {
        if (failing) throw new Error("disk went away");
        return conversationWith([FORK_A]);
      }
      return undefined;
    });
    ws.installForkHistoryRefresh();
    await placeRegisteredFork(AGENT_1);
    expect(state.runtimes[FORK_A]?.hydration_error).toContain("disk went away");
    failing = false;

    completeTurn(FORK_A);
    goIdle(FORK_A);

    await settled(() => state.runtimes[FORK_A]?.hydration_status === "complete");
    expect(state.runtimes[FORK_A]?.hydration_error).toBeUndefined();
    expect(importedTexts(ws)).toEqual([`inherited prompt for ${FORK_A}`]);
  });

  /// A reply on `agentId`: it starts, and ends as `outcome`. A completed or
  /// reported Codex reply ends carrying the id that matches it to its saved
  /// copy (`hydrationKey`); one that ends abnormally carries none.
  function reply(
    agentId: string,
    turnId: string,
    sendId: string,
    end: { outcome: TurnOutcome; hydrationKey?: string },
  ): void {
    fireTo(`agent:${agentId}`, {
      type: "turn_start",
      turn_id: turnId,
      send_id: sendId,
      started_at: "2026-05-16T00:00:03Z",
    });
    fireTo(`agent:${agentId}`, {
      type: "content_chunk",
      turn_id: turnId,
      kind: "text",
      text: "half an answer",
    });
    fireTo(`agent:${agentId}`, {
      type: "turn_end",
      turn_id: turnId,
      outcome: end.outcome,
      ended_at: "2026-05-16T00:00:04Z",
      hydration_key: end.hydrationKey ?? null,
    });
  }

  /// A Codex project whose fork's inherited history failed to load, then
  /// becomes loadable, with the automatic retry installed.
  async function forkWithFailedHistory(): Promise<{
    ws: Awaited<ReturnType<typeof loadWorkspaceState>>;
    state: Awaited<ReturnType<typeof loadAgentState>>;
    calls: string[];
  }> {
    let failing = true;
    const project = await codexProject(async (cmd) => {
      if (cmd === "fork_agent") return codexAgent(FORK_A, "cx-fork");
      if (cmd === "load_project_conversation") {
        if (failing) throw new Error("disk went away");
        return conversationWith([FORK_A]);
      }
      if (cmd === "send_message") return "msg";
      return undefined;
    });
    project.ws.installForkHistoryRefresh();
    await placeRegisteredFork(AGENT_1);
    expect(project.state.runtimes[FORK_A]?.hydration_status).toBe("failed");
    failing = false;
    return project;
  }

  it("retries automatically only once the fork has nothing running or queued", async () => {
    // Retrying when one reply ends would reread the fork's session file while
    // the next queued reply is being written to it, and the half-written copy
    // would show as a second reply.
    const { ws, state, calls } = await forkWithFailedHistory();
    // Two messages: the first runs, the second waits behind it.
    state.dispatchUserTurn(FORK_A, "user-1", "one", [], "send-1", "2026-05-16T00:00:01Z");
    state.dispatchUserTurn(FORK_A, "user-2", "two", [], "send-2", "2026-05-16T00:00:02Z");
    calls.length = 0;

    reply(FORK_A, "turn-1", "send-1", { outcome: { status: "completed" }, hydrationKey: "key-1" });
    await flushAsync();

    expect(calls).not.toContain("load_project_conversation");
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("failed");

    reply(FORK_A, "turn-2", "send-2", { outcome: { status: "completed" }, hydrationKey: "key-2" });
    expect(calls).not.toContain("load_project_conversation");
    goIdle(FORK_A);
    // Shown as loading for the whole read, so a new send to the fork waits.
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("loading");

    await settled(() => state.runtimes[FORK_A]?.hydration_status === "complete");
    expect(calls.filter((cmd) => cmd === "load_project_conversation")).toHaveLength(1);
    expect(importedTexts(ws)).toEqual([`inherited prompt for ${FORK_A}`]);
  });

  it("skips the automatic retry while a reply on screen can't be matched to its saved copy", async () => {
    // A Codex reply that ends abnormally (Codex exited mid-reply) carries no
    // id, so a reread would add its saved partial copy as a second reply. The
    // failure stays on screen with Retry instead, which still works.
    const { ws, state, calls } = await forkWithFailedHistory();
    state.dispatchUserTurn(FORK_A, "user-1", "one", [], "send-1", "2026-05-16T00:00:01Z");
    reply(FORK_A, "turn-1", "send-1", {
      outcome: {
        status: "failed",
        kind: "adapter_failure",
        message: "harness exited without terminal stream event",
      },
    });
    calls.length = 0;

    goIdle(FORK_A);
    await flushAsync();

    expect(calls).not.toContain("load_project_conversation");
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("failed");
    expect(state.runtimes[FORK_A]?.hydration_error).toContain("disk went away");
    expect(ws.historyRetryBlock(codexAgent(FORK_A, "cx-fork"))).toBeNull();
  });

  it("refuses a manual Retry while the fork is replying", async () => {
    let failing = true;
    const { ws, state, calls } = await codexProject(async (cmd) => {
      if (cmd === "fork_agent") return codexAgent(FORK_A, "cx-fork");
      if (cmd === "load_project_conversation") {
        if (failing) throw new Error("disk went away");
        return conversationWith([FORK_A]);
      }
      return undefined;
    });
    await placeRegisteredFork(AGENT_1);
    failing = false;
    state.runtimes[FORK_A] = { ...state.runtimes[FORK_A]!, run_status: "processing" };
    calls.length = 0;

    expect(ws.historyRetryBlock(codexAgent(FORK_A, "cx-fork"))).toBe(
      "Retry is available once cx-fork has finished replying, including any queued messages.",
    );
    await ws.retryAgentHistory(FORK_A);

    expect(calls).not.toContain("load_project_conversation");
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("failed");

    state.runtimes[FORK_A] = { ...state.runtimes[FORK_A]!, run_status: "idle" };
    expect(ws.historyRetryBlock(codexAgent(FORK_A, "cx-fork"))).toBeNull();
    await ws.retryAgentHistory(FORK_A);
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("complete");
  });

  it("refuses the project-wide Retry while any agent is replying", async () => {
    const { ws, state, calls } = await codexProject(async () => undefined);
    ws.conversations[PROJECT_1] = { items: [], status: "failed", error: "unreadable" };
    state.runtimes[AGENT_1] = { ...state.runtimes[AGENT_1]!, run_status: "processing" };

    expect(ws.projectHistoryRetryBlock(PROJECT_1)).toContain(
      "once every agent in this project has finished replying",
    );
    await ws.retryProjectHydration(PROJECT_1);

    expect(calls).not.toContain("load_project_conversation");
    expect(ws.conversations[PROJECT_1]?.status).toBe("failed");
  });

  it("holds the project as loading from the click while its Retry waits behind another read", async () => {
    // The compose bar holds sends while a project's history loads, so no reply
    // can start between the click and the read itself.
    const history = deferred<ProjectConversation>();
    let reads = 0;
    const { ws, state } = await codexProject(async (cmd) => {
      if (cmd === "fork_agent") return codexAgent(FORK_A, "cx-fork");
      if (cmd === "load_project_conversation") {
        reads += 1;
        return reads === 1 ? await history.promise : conversationWith([FORK_A]);
      }
      return undefined;
    });
    // A card fork's history read is in flight, queued on the project.
    await ws.forkAgentWithoutSending(AGENT_1);
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("loading");
    ws.conversations[PROJECT_1] = { items: [], status: "failed", error: "unreadable" };

    const retry = ws.retryProjectHydration(PROJECT_1);

    expect(ws.conversations[PROJECT_1]?.status).toBe("loading");
    history.resolve(conversationWith([FORK_A]));
    await retry;
    expect(ws.conversations[PROJECT_1]?.status).toBe("complete");
    expect(reads).toBe(2);
  });

  it("refuses a manual Retry for an ordinary agent while it is replying", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const plain = codexAgent(AGENT_2, "cx-2");
    await state.registerAgent(plain);
    ws.agentsByProject[PROJECT_1] = [plain];
    ws.conversations[PROJECT_1] = { items: [], status: "complete" };
    state.runtimes[AGENT_2] = {
      ...state.runtimes[AGENT_2]!,
      run_status: "processing",
      hydration_status: "failed",
      hydration_error: "unreadable",
    };
    invokeMock.mockClear();

    expect(ws.historyRetryBlock(plain)).toContain("has finished replying");
    await ws.retryAgentHistory(AGENT_2);

    expect(invokeMock).not.toHaveBeenCalledWith("load_project_conversation", expect.anything());
    expect(state.runtimes[AGENT_2]?.hydration_error).toBe("unreadable");
  });

  it("retries a fork whose history loaded once and failed a later project reload", async () => {
    let reload: "ok" | "fork-broken" = "ok";
    const { ws, state, calls } = await codexProject(async (cmd) => {
      if (cmd === "fork_agent") return codexAgent(FORK_A, "cx-fork");
      if (cmd === "load_project_conversation") {
        if (reload === "fork-broken") {
          return {
            items: [],
            agents: [
              { agent_id: AGENT_1, warnings: [] },
              { agent_id: FORK_A, warnings: [], load_error: "fork session unreadable" },
            ],
          } satisfies ProjectConversation;
        }
        return conversationWith([FORK_A]);
      }
      return undefined;
    });
    await placeRegisteredFork(AGENT_1);
    reload = "fork-broken";
    await ws.retryProjectHydration(PROJECT_1);
    expect(state.runtimes[FORK_A]?.hydration_error).toBe("fork session unreadable");
    reload = "ok";
    calls.length = 0;

    await ws.retryAgentHistory(FORK_A);

    expect(calls).toContain("load_project_conversation");
    expect(calls).not.toContain("fork_agent");
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("complete");
    expect(state.runtimes[FORK_A]?.hydration_error).toBeUndefined();
    expect(importedTexts(ws)).toEqual([`inherited prompt for ${FORK_A}`]);
    expect(state.transcripts[FORK_A]?.filter((turn) => turn.role === "agent")).toHaveLength(1);
  });

  it("leaves a fork's read to a project reload that is under way when its turn comes", async () => {
    // The reload rereads every agent, including the fork, so the fork's own
    // read is skipped: a targeted read would mark the project loaded holding
    // only the fork's turns. The fork shows no failure and isn't left loading.
    const { ws, state, calls } = await codexProject(async (cmd) => {
      if (cmd === "fork_agent") {
        ws.conversations[PROJECT_1] = { items: [], status: "loading" };
        return codexAgent(FORK_A, "cx-fork");
      }
      return undefined;
    });

    await placeRegisteredFork(AGENT_1);

    expect(calls).not.toContain("load_project_conversation");
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("complete");
    expect(state.runtimes[FORK_A]?.hydration_error).toBeUndefined();
  });

  it("retries a failed load through the project merge without forking again", async () => {
    let failing = true;
    const { ws, state, calls } = await codexProject(async (cmd) => {
      if (cmd === "fork_agent") return codexAgent(FORK_A, "cx-fork");
      if (cmd === "load_project_conversation") {
        if (failing) throw new Error("disk went away");
        return conversationWith([FORK_A]);
      }
      return undefined;
    });
    await placeRegisteredFork(AGENT_1);
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("failed");
    failing = false;
    calls.length = 0;

    await ws.retryAgentHistory(FORK_A);

    expect(calls).toEqual(expect.arrayContaining(["load_project_conversation"]));
    expect(calls).not.toContain("fork_agent");
    expect(state.runtimes[FORK_A]?.hydration_status).toBe("complete");
    expect(importedTexts(ws)).toEqual([`inherited prompt for ${FORK_A}`]);
  });
});

describe("one agent's history reread (Retry and attach)", () => {
  const SEND_1 = "00000000-0000-7000-8000-0000000000e1";
  const CODEX_FORK = "00000000-0000-7000-8000-0000000000c9";

  /// `AGENT_1`'s one exchange as the project read merges it: the prompt from
  /// the journal (send `SEND_1`), or from the session file when `imported`
  /// (an attached session's history predates Switchboard), and the reply. With
  /// `loadError` the agent's file couldn't be read, so only the journal's
  /// prompt is there.
  function exchange(opts: { loadError?: string; imported?: boolean } = {}): ProjectConversation {
    const prompt: ConversationItem = {
      kind: "user_message",
      id: opts.imported ? "imported-1" : SEND_1,
      send_id: opts.imported ? null : SEND_1,
      agent_ids: [AGENT_1],
      text: "hello",
      at: "2026-05-16T00:00:01Z",
    };
    const replyItem: ConversationItem = {
      kind: "agent_turn",
      turn_id: "reply-1",
      agent_id: AGENT_1,
      send_id: opts.imported ? null : SEND_1,
      started_at: "2026-05-16T00:00:02Z",
      ended_at: "2026-05-16T00:00:03Z",
      status: "complete",
      items: [{ item_kind: "text", kind: "text", text: "hi" }],
      hydration_key: "k1",
    };
    return {
      items: opts.loadError === undefined ? [prompt, replyItem] : [prompt],
      agents: [{ agent_id: AGENT_1, warnings: [], load_error: opts.loadError ?? null }],
    };
  }

  /// Route the project IPC: `read` answers each project read (counted in
  /// `reads()`), and the roster is whatever `roster` holds when asked.
  function backend(
    roster: () => AgentRecord[],
    read: (n: number) => Promise<ProjectConversation>,
  ): { reads: () => number } {
    let reads = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      switch (cmd) {
        case "open_project":
          return { id: PROJECT_1, name: "p", created_at: "2026-05-16T00:00:00Z" };
        case "list_agents":
          return roster();
        case "project_session_fingerprints":
          return [];
        case "load_project_conversation":
          reads += 1;
          return await read(reads);
        default:
          return undefined;
      }
    });
    return { reads: () => reads };
  }

  /// How many times the prompt `text` shows in the project's transcript.
  async function promptRows(text: string): Promise<number> {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const { buildUnifiedRows } = await import("./unified");
    const turns = (ws.agentsByProject[PROJECT_1] ?? []).flatMap(
      (member) => state.transcripts[member.id] ?? [],
    );
    return buildUnifiedRows(turns, ws.conversations[PROJECT_1]?.items ?? []).filter(
      (row) => row.kind === "user" && row.text === text,
    ).length;
  }

  it("shows an agent's messages once after Retry recovers its history", async () => {
    // The project's journal already holds the agent's prompt. A Retry that
    // loaded the agent on its own put its prompts in its own column as well,
    // so each showed twice.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    let broken = true;
    backend(
      () => [agent(AGENT_1, PROJECT_1)],
      async () => exchange(broken ? { loadError: "corrupt sidecar" } : {}),
    );
    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(state.runtimes[AGENT_1]?.hydration_status).toBe("failed"));
    broken = false;

    await ws.retryAgentHistory(AGENT_1);

    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("complete");
    expect(state.runtimes[AGENT_1]?.hydration_error).toBeUndefined();
    expect(state.transcripts[AGENT_1]?.filter((turn) => turn.role === "agent")).toHaveLength(1);
    expect(await promptRows("hello")).toBe(1);
  });

  it("shows an attached session's messages once, also after a later project read", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const attached = agent(AGENT_1, PROJECT_1);
    let roster: AgentRecord[] = [];
    backend(
      () => roster,
      async () => (roster.length === 0 ? { items: [], agents: [] } : exchange({ imported: true })),
    );
    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(ws.conversations[PROJECT_1]?.status).toBe("complete"));

    roster = [attached];
    await state.registerAgent(attached);
    ws.addAgentToProjectRoster(attached);
    await ws.loadAttachedAgentHistory(AGENT_1);

    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("complete");
    expect(await promptRows("hello")).toBe(1);

    await ws.retryProjectHydration(PROJECT_1);
    expect(await promptRows("hello")).toBe(1);
  });

  it("waits for the project's first load when attaching during it, then reads the agent", async () => {
    // The first load may have started before the agent existed, so its result
    // can't be relied on to include it. The attach's read waits behind it.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const attached = agent(AGENT_1, PROJECT_1);
    const firstLoad = deferred<ProjectConversation>();
    let roster: AgentRecord[] = [];
    const { reads } = backend(
      () => roster,
      async (n) => (n === 1 ? await firstLoad.promise : exchange({ imported: true })),
    );
    await ws.activateProject(PROJECT_1);
    expect(ws.conversations[PROJECT_1]?.status).toBe("loading");

    roster = [attached];
    await state.registerAgent(attached);
    ws.addAgentToProjectRoster(attached);
    const attaching = ws.loadAttachedAgentHistory(AGENT_1);
    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("loading");
    await flushAsync();
    expect(reads()).toBe(1);

    firstLoad.resolve({ items: [], agents: [] });
    await attaching;

    expect(reads()).toBe(2);
    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("complete");
    expect(state.transcripts[AGENT_1]?.filter((turn) => turn.role === "agent")).toHaveLength(1);
    expect(await promptRows("hello")).toBe(1);
  });

  it("keeps an attached agent loading through its own read when the first load already included it", async () => {
    // The attach finished before the first load read the agent list, so that
    // load applies the agent and marks it loaded. Its own read still follows,
    // and sends to it must keep waiting until that read ends.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const attached = agent(AGENT_1, PROJECT_1);
    const firstLoad = deferred<ProjectConversation>();
    const ownRead = deferred<ProjectConversation>();
    let roster: AgentRecord[] = [];
    const { reads } = backend(
      () => roster,
      async (n) => (n === 1 ? await firstLoad.promise : await ownRead.promise),
    );
    await ws.activateProject(PROJECT_1);
    roster = [attached];
    await state.registerAgent(attached);
    ws.addAgentToProjectRoster(attached);
    const attaching = ws.loadAttachedAgentHistory(AGENT_1);

    firstLoad.resolve(exchange({ imported: true }));
    await vi.waitFor(() => expect(reads()).toBe(2));

    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("loading");
    ownRead.resolve(exchange({ imported: true }));
    await attaching;
    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("complete");
    expect(state.transcripts[AGENT_1]?.filter((turn) => turn.role === "agent")).toHaveLength(1);
    expect(await promptRows("hello")).toBe(1);
  });

  it("refuses Retry until the project's history has loaded, and says why", async () => {
    // Retry rereads through the project read. Run while the project's history
    // is loading or failed, it would mark the project loaded holding only this
    // agent's turns; the project's own load or Retry reads the agent anyway.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const failing = agent(AGENT_1, PROJECT_1);
    const { reads } = backend(
      () => [failing],
      async () => exchange({ loadError: "corrupt sidecar" }),
    );
    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(state.runtimes[AGENT_1]?.hydration_status).toBe("failed"));

    for (const status of ["loading", "failed"] as const) {
      ws.conversations[PROJECT_1] = { items: [], status };
      expect(ws.historyRetryBlock(failing)).toBe(
        "Retry is available once the project's history has loaded.",
      );
      await ws.retryAgentHistory(AGENT_1);
      expect(reads()).toBe(1);
      expect(state.runtimes[AGENT_1]?.hydration_error).toBe("corrupt sidecar");
    }

    ws.conversations[PROJECT_1] = { items: [], status: "complete" };
    expect(ws.historyRetryBlock(failing)).toBeNull();
  });

  it("reads once for overlapping Retry clicks, and shows a failed Retry's reason", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const gate = deferred<void>();
    const { reads } = backend(
      () => [agent(AGENT_1, PROJECT_1)],
      async (n) => {
        if (n === 1) return exchange({ loadError: "corrupt sidecar" });
        await gate.promise;
        throw new Error("still broken");
      },
    );
    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(state.runtimes[AGENT_1]?.hydration_status).toBe("failed"));

    const first = ws.retryAgentHistory(AGENT_1);
    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("loading");
    expect(state.runtimes[AGENT_1]?.hydration_error).toBeUndefined();
    const second = ws.retryAgentHistory(AGENT_1);
    gate.resolve();
    await Promise.all([first, second]);

    expect(reads()).toBe(2);
    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("failed");
    expect(state.runtimes[AGENT_1]?.hydration_error).toBe("still broken");
  });

  it("keeps a Codex fork's 'earlier conversation unavailable' notice when Retry runs after a restart", async () => {
    // After a restart Switchboard no longer knows the agent is a fork, so its
    // Retry is any agent's. The per-agent load it used to take dropped the
    // notice, leaving the fork's history silently short.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const fork: AgentRecord = {
      ...agent(CODEX_FORK, PROJECT_1),
      name: "cx-fork",
      harness: "codex",
      session_locator: { codex: { thread_id: "thread-c9", partition_date: "2026-10-11" } },
    };
    const notice: ConversationItem = {
      kind: "system_marker",
      id: "gap-1",
      agent_id: CODEX_FORK,
      marker: {
        marker_kind: "inherited_history_unavailable",
        reason: "not_found",
        rollout_id: "parent-rollout",
      },
      at: "2026-10-11T00:00:00Z",
    };
    let broken = true;
    backend(
      () => [fork],
      async () =>
        broken
          ? {
              items: [],
              agents: [{ agent_id: CODEX_FORK, warnings: [], load_error: "unreadable" }],
            }
          : { items: [notice], agents: [{ agent_id: CODEX_FORK, warnings: [], load_error: null }] },
    );
    await ws.activateProject(PROJECT_1);
    await vi.waitFor(() => expect(state.runtimes[CODEX_FORK]?.hydration_status).toBe("failed"));
    broken = false;

    await ws.retryAgentHistory(CODEX_FORK);

    expect(state.runtimes[CODEX_FORK]?.hydration_status).toBe("complete");
    expect(ws.conversations[PROJECT_1]?.items).toContainEqual(notice);
  });
});

describe("project idle predicate", () => {
  async function loadWorkflowState() {
    return await import("$lib/state/workflows.svelte");
  }

  function runningRun(over: Partial<import("$lib/types").WorkflowRunInfo> = {}) {
    return {
      run_id: "run-1",
      workflow: "review-and-recommend",
      step: 0,
      total: 3,
      status: "running" as const,
      reason: null,
      steps: [],
      ...over,
    };
  }

  it("treats a project with a running workflow and no live sends as busy", async () => {
    // The clause `liveProjectSends` alone gets wrong: a workflow between steps
    // dispatches nothing, so send liveness reads empty while work continues.
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    ws.agentsByProject[PROJECT_1] = [agent(AGENT_1, PROJECT_1)];
    wf.workflowRuns[PROJECT_1] = [runningRun()];

    expect(ws.liveProjectSends(PROJECT_1).size).toBe(0);
    expect(ws.projectIsIdle(PROJECT_1)).toBe(false);
  });

  it("treats a held failed workflow run as idle", async () => {
    // A failed run is retained until the user dismisses it, but nothing is
    // executing — the project is genuinely quiet.
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    ws.agentsByProject[PROJECT_1] = [agent(AGENT_1, PROJECT_1)];
    wf.workflowRuns[PROJECT_1] = [runningRun({ status: "failed", reason: "boom" })];

    expect(ws.projectIsIdle(PROJECT_1)).toBe(true);
  });

  it("treats a project with a live send as busy", async () => {
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a];
    await state.registerAgent(a);
    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", "2026-05-16T00:00:00Z");

    expect(ws.projectIsIdle(PROJECT_1)).toBe(false);
  });

  it("marks a background project completed when its last live send drains", async () => {
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p];
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a];
    await state.registerAgent(a);
    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", p.last_activity);
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBe(true);
  });

  it("reports any project busy while a send or a workflow runs, and not once both end", async () => {
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p, project(PROJECT_2, "2026-05-16T00:00:00Z")];
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a];
    ws.agentsByProject[PROJECT_2] = [];
    await state.registerAgent(a);
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();
    expect(ws.anyProjectBusy.value).toBe(false);

    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", p.last_activity);
    wf.workflowRuns[PROJECT_2] = [runningRun()];
    await tick();
    expect(ws.anyProjectBusy.value).toBe(true);

    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();
    expect(ws.anyProjectBusy.value).toBe(true);

    wf.workflowRuns[PROJECT_2] = [];
    await tick();
    expect(ws.anyProjectBusy.value).toBe(false);
  });

  it("marks a background project completed when its workflow terminalizes with no live sends", async () => {
    // The transition the old send-pair-only observer could not see at all.
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    ws.projects.list = [project(PROJECT_1, "2026-05-16T00:00:00Z")];
    ws.agentsByProject[PROJECT_1] = [agent(AGENT_1, PROJECT_1)];
    wf.workflowRuns[PROJECT_1] = [runningRun()];
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    wf.workflowRuns[PROJECT_1] = [];
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBe(true);
  });

  it("does not mark completed while a workflow still runs after the last send drains", async () => {
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p];
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a];
    wf.workflowRuns[PROJECT_1] = [runningRun()];
    await state.registerAgent(a);
    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", p.last_activity);
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBeUndefined();

    // …and the second half: once the workflow ends too, the mark appears. The
    // negative alone would also pass against a predicate that never fires.
    wf.workflowRuns[PROJECT_1] = [];
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBe(true);
  });

  it("does not mark completed while sends are live after the workflow terminalizes", async () => {
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p];
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a];
    wf.workflowRuns[PROJECT_1] = [runningRun()];
    await state.registerAgent(a);
    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", p.last_activity);
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    wf.workflowRuns[PROJECT_1] = [];
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBeUndefined();

    // …and the second half: once the send drains too, the mark appears.
    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBe(true);
  });

  it("keeps last-activity stamping on send pairs, not on the idle transition", async () => {
    // The observer's two jobs must stay separate: `last_activity` tracks
    // individual send completions (and must fire while the project is still
    // busy), while background-completed tracks the whole project going quiet.
    // Collapsing them onto one loop breaks one direction or the other.
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    ws.projects.list = [project(PROJECT_1, "2026-05-16T00:00:00Z")];
    ws.agentsByProject[PROJECT_1] = [agent(AGENT_1, PROJECT_1)];
    wf.workflowRuns[PROJECT_1] = [runningRun()];
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    wf.workflowRuns[PROJECT_1] = [];
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBe(true);
    expect(ws.projectActivityOverrides[PROJECT_1]).toBeUndefined();
  });

  it("forgets a deleted project's tracked work so a re-add cannot notify", async () => {
    // The deletion path is notifiable, not merely leaky: a recipient that already
    // completed keeps its outcome, so the accumulator can be complete and worth
    // reporting. Teardown can't flush it (the stale busy flag blocks), and the
    // project then leaves the observer's candidate set — so without an explicit
    // forget, a project re-entering the list under that id releases a banner
    // about work that finished before the deletion.
    //
    // Deletion, not hiding: hiding a directory deliberately keeps its projects
    // loaded and running, so its tracked work must *survive*.
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const tracker = await import("./sendCompletion");
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p];
    const agentA = agent(AGENT_1, PROJECT_1);
    const agentB = agent(AGENT_2, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [agentA, agentB];
    await state.registerAgent(agentA);
    await state.registerAgent(agentB);

    // One recipient completed, the other still running when the directory goes.
    tracker.registerSend("send-1", PROJECT_1, p.name, [
      { id: AGENT_1, name: "claude" },
      { id: AGENT_2, name: "codex" },
    ]);
    tracker.settleRecipient("send-1", AGENT_1, "completed");
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "workspace_status") return { persistable: true };
      if (cmd === "list_projects") return [];
      return undefined;
    });
    await ws.deleteProject(PROJECT_1);
    await tick();

    expect(tracker._testing.projectCount()).toBe(0);
    const notifiedDuringTeardown = invokeMock.mock.calls.filter(([cmd]) => cmd === "notify");
    expect(notifiedDuringTeardown).toHaveLength(0);

    // The re-add: the project is a candidate again and the observer pushes it
    // idle. Nothing stale is left to release.
    ws.projects.list = [p];
    ws.agentsByProject[PROJECT_1] = [agentA];
    await tick();

    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "notify")).toHaveLength(0);
  });

  it("sees a project that has workflow runs but no roster entry", async () => {
    // The union in the activity snapshot exists for this candidate. It is not
    // reachable through today's load path (`ensureProjectLoaded` assigns the
    // roster before it subscribes to workflows), so this pins the union's intent
    // rather than a current occurrence: a plausible refactor — subscribing
    // earlier so no progress events are missed — makes it reachable, and without
    // the union the project would silently drop out of the observer.
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    ws.projects.list = [project(PROJECT_1, "2026-05-16T00:00:00Z")];
    wf.workflowRuns[PROJECT_1] = [runningRun()];

    expect(ws.agentsByProject[PROJECT_1]).toBeUndefined();
    expect(ws.projectIsIdle(PROJECT_1)).toBe(false);

    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();
    wf.workflowRuns[PROJECT_1] = [];
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBe(true);
  });

  it("deleting a workflow-only-busy project clears the observer's non-idle memory", async () => {
    // Mirrors the send-busy deletion test for the case the non-idle snapshot was
    // added for. Without the teardown filter, dropping the project from the
    // candidate set reads as a not-idle -> idle transition and re-marks it
    // completed after the teardown already cleared the flag — so a project
    // re-entering the list under that id would show a green "finished" checkmark
    // for work it never ran.
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p];
    ws.agentsByProject[PROJECT_1] = [agent(AGENT_1, PROJECT_1)];
    wf.workflowRuns[PROJECT_1] = [runningRun()];
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "workspace_status") {
        return { persistable: true };
      }
      if (cmd === "list_projects") {
        return [];
      }
      return undefined;
    });

    await ws.deleteProject(PROJECT_1);
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBeUndefined();
    expect(ws.projects.list).toEqual([]);
  });

  it("never marks the project the user is looking at", async () => {
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    ws.projects.list = [project(PROJECT_1, "2026-05-16T00:00:00Z")];
    ws.agentsByProject[PROJECT_1] = [agent(AGENT_1, PROJECT_1)];
    ws.selection.activeProjectId = PROJECT_1;
    wf.workflowRuns[PROJECT_1] = [runningRun()];
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    wf.workflowRuns[PROJECT_1] = [];
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBeUndefined();
  });
});

describe("reading mode fallback", () => {
  // Reading mode's auto-off is normally owned by the completion flush. This is
  // the narrow fallback for a project that goes idle with **nothing tracked** —
  // turns observed after a webview reload were never registered, so no flush
  // will ever run for them and the mode would stay on forever.

  async function loadWorkflowState() {
    return await import("$lib/state/workflows.svelte");
  }

  async function loadReadingMode() {
    return await import("./readingMode.svelte");
  }

  function runningRun() {
    return {
      run_id: "run-1",
      workflow: "review-and-recommend",
      step: 0,
      total: 3,
      status: "running" as const,
      reason: null,
      steps: [],
    };
  }

  it("clears reading mode when untracked work goes idle", async () => {
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const reading = await loadReadingMode();
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p];
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a];
    await state.registerAgent(a);
    // Dispatched without `registerSend` — the shape of a turn the completion
    // tracker never saw.
    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", p.last_activity);
    reading.toggleReadingMode(PROJECT_1);
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();
    expect(reading.isReadingMode(PROJECT_1)).toBe(true);

    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();

    expect(reading.isReadingMode(PROJECT_1)).toBe(false);
  });

  it("stays on for an already-quiet project, because it is edge-triggered", async () => {
    // The reason this fallback is edge-triggered and the flush is level-checked.
    // A level-checked version would see "idle and nothing tracked" the moment
    // reading mode is switched on here and clear it immediately — a click that
    // visibly does nothing.
    const ws = await loadWorkspaceState();
    const reading = await loadReadingMode();
    ws.projects.list = [project(PROJECT_1, "2026-05-16T00:00:00Z")];
    ws.agentsByProject[PROJECT_1] = [agent(AGENT_1, PROJECT_1)];
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    reading.toggleReadingMode(PROJECT_1);
    // Re-run the observer via an unrelated change (another project's roster
    // loading). The effect re-runs constantly in production — on every streamed
    // chunk — so "nothing has re-evaluated yet" is not what keeps reading mode
    // on here; being edge-triggered is.
    ws.agentsByProject[PROJECT_2] = [agent(AGENT_2, PROJECT_2)];
    await tick();
    await tick();

    expect(reading.isReadingMode(PROJECT_1)).toBe(true);
  });

  it("stays out of the way while a notification is still in flight", async () => {
    // Without the in-flight guard this branch recreates the suppression race the
    // flush's ordering exists to prevent: the flush has already drained the
    // accumulator by the time the idle edge fires, so an emptiness-only guard
    // would clear reading mode — restoring the project's visibility — while the
    // notification is still travelling to the gate.
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const reading = await loadReadingMode();
    const tracker = await import("./sendCompletion");
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p];
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a];
    await state.registerAgent(a);

    let release: () => void = () => {};
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "notify") return await new Promise<void>((resolve) => (release = resolve));
      return undefined;
    });

    tracker.registerSend("send-1", PROJECT_1, p.name, [{ id: AGENT_1, name: "claude" }]);
    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", p.last_activity);
    reading.toggleReadingMode(PROJECT_1);
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    tracker.settleRecipient("send-1", AGENT_1, "completed");
    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();

    expect(tracker.isFlushing(PROJECT_1)).toBe(true);
    expect(reading.isReadingMode(PROJECT_1)).toBe(true);

    release();
    await vi.waitFor(() => expect(reading.isReadingMode(PROJECT_1)).toBe(false));
  });

  it("stays out of the way while tracked work has not settled", async () => {
    // The other guard: a cancelled queued send leaves liveness before its
    // outcome arrives, so the project looks idle with the flush still pending.
    const state = await loadAgentState();
    const ws = await loadWorkspaceState();
    const reading = await loadReadingMode();
    const tracker = await import("./sendCompletion");
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p];
    const a = agent(AGENT_1, PROJECT_1);
    ws.agentsByProject[PROJECT_1] = [a];
    await state.registerAgent(a);

    tracker.registerSend("send-1", PROJECT_1, p.name, [{ id: AGENT_1, name: "claude" }]);
    state.dispatchUserTurn(AGENT_1, "user-1", "go", [], "send-1", p.last_activity);
    reading.toggleReadingMode(PROJECT_1);
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    const rt = state.runtimes[AGENT_1];
    if (rt === undefined) throw new Error("unreachable");
    state.runtimes[AGENT_1] = { ...rt, run_status: "idle", pending_sends: undefined };
    await tick();

    expect(tracker.isFlushing(PROJECT_1)).toBe(false);
    expect(reading.isReadingMode(PROJECT_1)).toBe(true);

    // …and the second half: once the outcome lands, the flush runs and owns the
    // clear. The negative alone would pass against a fallback that never fires.
    tracker.settleRecipient("send-1", AGENT_1, "cancelled");
    await tick();
    expect(reading.isReadingMode(PROJECT_1)).toBe(false);
  });

  it("clears reading mode for the project the user is looking at", async () => {
    // Unlike the sidebar checkmark, this is not filtered by the active project —
    // reading mode only ever applies to a project the user *is* looking at.
    const ws = await loadWorkspaceState();
    const wf = await loadWorkflowState();
    const reading = await loadReadingMode();
    ws.projects.list = [project(PROJECT_1, "2026-05-16T00:00:00Z")];
    ws.agentsByProject[PROJECT_1] = [agent(AGENT_1, PROJECT_1)];
    ws.selection.activeProjectId = PROJECT_1;
    wf.workflowRuns[PROJECT_1] = [runningRun()];
    reading.toggleReadingMode(PROJECT_1);
    observerStops.push(ws.startProjectActivityObserver(() => "2026-05-25T12:00:00.000Z"));
    await tick();

    wf.workflowRuns[PROJECT_1] = [];
    await tick();

    expect(ws.backgroundCompletedProjectIds[PROJECT_1]).toBeUndefined();
    expect(reading.isReadingMode(PROJECT_1)).toBe(false);
  });

  it("drops reading mode when the project is deleted", async () => {
    const ws = await loadWorkspaceState();
    const reading = await loadReadingMode();
    const p = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [p];
    ws.agentsByProject[PROJECT_1] = [agent(AGENT_1, PROJECT_1)];
    reading.toggleReadingMode(PROJECT_1);

    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "workspace_status") return { persistable: true };
      if (cmd === "list_projects") return [];
      return undefined;
    });
    await ws.deleteProject(PROJECT_1);

    expect(reading.isReadingMode(PROJECT_1)).toBe(false);
  });
});

describe("workspace registry reads", () => {
  /// `list_projects` answers in order from a queue of deferred reads, so a test
  /// can release each read when it chooses and count how many were issued.
  function deferredListReads(reply?: (cmd: string) => Promise<unknown>): {
    release: (rows: ProjectListing[]) => void;
    fail: (message: string) => void;
    reads: () => number;
  } {
    const pending: { resolve: (rows: ProjectListing[]) => void; reject: (e: Error) => void }[] = [];
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "workspace_status") return { persistable: true };
      if (cmd === "list_projects") {
        return new Promise((resolve, reject) => pending.push({ resolve, reject }));
      }
      if (cmd === "rename_project" && reply === undefined) {
        return {
          ...project(args?.projectId as string, "2026-05-16T00:00:00Z"),
          name: args?.newName as string,
        };
      }
      return cmd === "desktop_pending_syncs" ? [] : reply?.(cmd);
    });
    const take = () => {
      const next = pending.shift();
      if (next === undefined) throw new Error("no list read in flight");
      return next;
    };
    return {
      release: (rows) => take().resolve(rows),
      fail: (message) => take().reject(new Error(message)),
      reads: () => pending.length,
    };
  }

  it("re-reads when a rename outran the list read, and the newer name stays", async () => {
    const ws = await loadWorkspaceState();
    const before = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [before];
    const backend = deferredListReads();

    const read = ws.loadWorkspace();
    await ws.renameProject(PROJECT_1, "renamed");
    expect(ws.projects.list[0]?.name).toBe("renamed");

    backend.release([before]);
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    expect(ws.projects.list[0]?.name).toBe("renamed");
    backend.release([{ ...before, name: "renamed" }]);
    await read;

    expect(ws.projects.list[0]?.name).toBe("renamed");
  });

  it("fails rather than pretending, when mutations keep outrunning the read", async () => {
    const ws = await loadWorkspaceState();
    const before = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [before];
    const backend = deferredListReads();

    const read = ws.loadWorkspace();
    for (let i = 0; i < 3; i += 1) {
      await ws.renameProject(PROJECT_1, `renamed-${i}`);
      backend.release([before]);
      if (i < 2) await vi.waitFor(() => expect(backend.reads()).toBe(1));
    }

    await expect(read).rejects.toThrow("kept changing");
    expect(ws.projects.list[0]?.name).toBe("renamed-2");
  });

  it("applies the final archive revision after three events overtake consecutive reads", async () => {
    const ws = await loadWorkspaceState();
    const before = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [before];
    const backend = deferredListReads();
    await ws.installDesktopSync();

    fireTo("projects_changed", null);
    for (let revision = 0; revision < 3; revision += 1) {
      await vi.waitFor(() => expect(backend.reads()).toBe(1));
      fireTo("projects_changed", null);
      backend.release([{ ...before, archived: revision % 2 === 1, archive_revision: revision }]);
    }
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    backend.release([{ ...before, archived: true, archive_revision: 3 }]);
    await vi.waitFor(() =>
      expect(ws.projects.list[0]).toMatchObject({ archived: true, archive_revision: 3 }),
    );
  });

  it.each([true, false])(
    "discards a pre-write archive list when the event arrives before the reply: %s",
    async (eventFirst) => {
      const ws = await loadWorkspaceState();
      const before = project(PROJECT_1, "2026-05-16T00:00:00Z");
      ws.projects.list = [before];
      const write = deferred<void>();
      const backend = deferredListReads(async (cmd) =>
        cmd === "set_project_archived" ? write.promise : undefined,
      );
      await ws.installDesktopSync();
      const reading = ws.loadWorkspace();
      const updating = ws.setProjectArchived(PROJECT_1, true);
      if (eventFirst) fireTo("projects_changed", null);
      write.resolve();
      await flushAsync();
      backend.release([{ ...before, name: "stale" }]);
      await vi.waitFor(() => expect(backend.reads()).toBe(1));
      expect(ws.projects.list[0]?.name).toBe(before.name);
      if (!eventFirst) fireTo("projects_changed", null);
      const restored = { ...before, archived: false, archive_revision: 2 };
      backend.release([{ ...before, archived: true, archive_revision: 1 }]);
      if (!eventFirst) {
        await vi.waitFor(() => expect(backend.reads()).toBe(1));
        backend.release([restored]);
      }
      await Promise.all([reading, updating]);
      expect(ws.projects.list[0]).toMatchObject(
        eventFirst ? { archived: true, archive_revision: 1 } : restored,
      );
    },
  );

  it("retries a list read without reporting an archive failure after a successful write", async () => {
    const ws = await loadWorkspaceState();
    const before = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [before];
    const backend = deferredListReads();
    const updating = ws.setProjectArchived(PROJECT_1, true);
    const outcome = expect(updating).resolves.toBeUndefined();
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    backend.fail("list unavailable");
    await outcome;
    expect(ws.projectArchiveUpdates[PROJECT_1]).toBeUndefined();
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    backend.release([{ ...before, archived: true, archive_revision: 1 }]);
    await vi.waitFor(() => expect(ws.projects.list[0]?.archived).toBe(true));
  });

  it("preserves authoritative archive state when an older rename reply arrives", async () => {
    const ws = await loadWorkspaceState();
    const before = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [before];
    const reply = deferred<ProjectListing>();
    const backend = deferredListReads(async (cmd) =>
      cmd === "rename_project" ? reply.promise : undefined,
    );
    const renaming = ws.renameProject(PROJECT_1, "renamed");
    const reading = ws.loadWorkspace();
    backend.release([{ ...before, archived: true, archive_revision: 1 }]);
    await reading;
    reply.resolve({ ...before, name: "renamed" });
    await renaming;
    expect(ws.projects.list[0]).toMatchObject({
      name: "renamed",
      archived: true,
      archive_revision: 1,
    });
  });

  it("discards a late archive refusal after a newer archive state arrives", async () => {
    const ws = await loadWorkspaceState();
    const before = project(PROJECT_1, "2026-05-16T00:00:00Z");
    ws.projects.list = [before];
    const write = deferred<void>();
    const backend = deferredListReads(async (cmd) => {
      if (cmd === "set_project_archived") {
        await write.promise;
        throw new Error("project is busy");
      }
    });
    const updating = ws.setProjectArchived(PROJECT_1, true);
    const outcome = expect(updating).rejects.toThrow("project is busy");
    const reading = ws.loadWorkspace();
    backend.release([{ ...before, archived: true, archive_revision: 1 }]);
    await reading;
    write.resolve();
    await outcome;
    expect(ws.projectArchiveUpdates[PROJECT_1]).toBeUndefined();
  });

  it("does not poll again after deleting an archive with an activity read in flight", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const ws = await loadWorkspaceState();
      const archived = { ...project(PROJECT_1, "2026-05-16T00:00:00Z"), archived: true };
      const activity = deferred<{ busy_agents: string[]; run_id: null }>();
      let reads = 0;
      invokeMock.mockImplementation(async (cmd) => {
        if (cmd === "list_projects") return [archived];
        if (cmd === "workspace_status") return { persistable: true };
        if (cmd === "archived_project_activity") {
          reads += 1;
          return activity.promise;
        }
      });
      await ws.loadWorkspace();
      expect(reads).toBe(1);
      await ws.deleteProject(PROJECT_1);
      activity.resolve({ busy_agents: [AGENT_1], run_id: null });
      await vi.advanceTimersByTimeAsync(2000);
      expect(reads).toBe(1);
      expect(ws.projects.list).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("gives a caller that arrives mid-read one more read, then resolves everyone", async () => {
    const ws = await loadWorkspaceState();
    const backend = deferredListReads();
    const first = project(PROJECT_1, "2026-05-16T00:00:00Z");
    const second = project(PROJECT_2, "2026-05-17T00:00:00Z");

    const early = ws.loadWorkspace();
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    const late = ws.refreshProjectRegistry();
    let lateSettled = false;
    void late.then(() => (lateSettled = true));

    backend.release([first]);
    // The first snapshot is applied (it is current), then the late caller's
    // read is issued — a peer read never invalidates a snapshot.
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    expect(ws.projects.list.map((p) => p.id)).toEqual([PROJECT_1]);
    expect(lateSettled).toBe(false);

    backend.release([first, second]);
    await Promise.all([early, late]);
    expect(ws.projects.list.map((p) => p.id).sort()).toEqual([PROJECT_1, PROJECT_2].sort());
  });

  it("picks up a caller that lands between a read resolving and its apply", async () => {
    // The interleaving the loader's no-await section exists for: the second
    // call is made synchronously after the first read's promise resolves, so
    // it runs before the loader's continuation.
    const ws = await loadWorkspaceState();
    const backend = deferredListReads();
    const rows = [project(PROJECT_1, "2026-05-16T00:00:00Z")];

    const early = ws.loadWorkspace();
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    backend.release(rows);
    const late = ws.loadWorkspace();
    expect(late).toBe(early);

    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    backend.release(rows);
    await late;
    expect(ws.projects.list.map((p) => p.id)).toEqual([PROJECT_1]);
  });

  it("rejects every waiter when the shared read fails", async () => {
    const ws = await loadWorkspaceState();
    const backend = deferredListReads();

    const early = ws.loadWorkspace();
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    const late = ws.loadWorkspace();
    backend.fail("registry unreadable");

    await expect(early).rejects.toThrow("registry unreadable");
    await expect(late).rejects.toThrow("registry unreadable");
    // The slot is released: a fresh read runs afterwards, and the background
    // refresh swallows a failure rather than rejecting.
    const retry = ws.refreshProjectRegistry();
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    backend.fail("still unreadable");
    await expect(retry).resolves.toBeUndefined();
    const recovered = ws.loadWorkspace();
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    backend.release([project(PROJECT_1, "2026-05-16T00:00:00Z")]);
    await recovered;
    expect(ws.projects.list.map((p) => p.id)).toEqual([PROJECT_1]);
  });

  it("abandons a read that a test reset left in flight", async () => {
    const ws = await loadWorkspaceState();
    const backend = deferredListReads();

    const stale = ws.loadWorkspace();
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    ws._testing.reset();
    backend.release([project(PROJECT_1, "2026-05-16T00:00:00Z")]);
    await stale;

    expect(ws.projects.list).toEqual([]);
  });

  it("coalesces overlapping background refreshes into one call", async () => {
    const ws = await loadWorkspaceState();
    const backend = deferredListReads();

    const first = ws.refreshProjectRegistry();
    const second = ws.refreshProjectRegistry();
    expect(second).toBe(first);
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    backend.release([project(PROJECT_1, "2026-05-16T00:00:00Z")]);
    await first;
    expect(ws.projects.list.map((p) => p.id)).toEqual([PROJECT_1]);

    const third = ws.refreshProjectRegistry();
    expect(third).not.toBe(first);
    await vi.waitFor(() => expect(backend.reads()).toBe(1));
    backend.release([]);
    await third;
    expect(ws.projects.list).toEqual([]);
  });
});

describe("project read serialization", () => {
  /// Give queued reads enough turns to drain.
  async function settle(): Promise<void> {
    for (let i = 0; i < 40; i += 1) {
      await tick();
      await new Promise((r) => setTimeout(r, 1));
    }
  }

  it("runs overlapping project reads one at a time", async () => {
    // Every read rebuilds and *replaces* the project's whole overlay, so two
    // running at once do not merge — the later-finishing one wins outright, and
    // an older read landing last reverts the view. Three branches, not two,
    // because serializing only the second against the first still lets the third
    // run concurrently with it.
    const ws = await loadWorkspaceState();
    const forks = ["f1", "f2", "f3"].map((suffix, idx) => ({
      ...agent(`00000000-0000-7000-8000-0000000000${suffix}`, PROJECT_1),
      name: `branch-${idx}`,
      forked_from_session: "00000000-0000-7000-8000-0000000000aa",
    }));

    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") {
        return { items: [], agents: [] } satisfies ProjectConversation;
      }
      return undefined;
    });
    const state = await loadAgentState();
    ws.agentsByProject[PROJECT_1] = forks;
    for (const f of forks) await state.registerAgent(f);
    await ws.hydrateProject(PROJECT_1);
    expect(ws.conversations[PROJECT_1]?.status).toBe("complete");
    ws.installForkHistoryRefresh();

    // From here every read is gated, so overlap is observable.
    const order: string[] = [];
    const gates: (() => void)[] = [];
    let seq = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "load_project_conversation") {
        seq += 1;
        const id = `load-${seq}`;
        order.push(`start:${id}`);
        await new Promise<void>((resolve) => gates.push(resolve));
        order.push(`end:${id}`);
        return { items: [], agents: [] } satisfies ProjectConversation;
      }
      return undefined;
    });

    // All three branches' first turns complete together — the case the
    // fork-history loader's own comment describes.
    let turn = 0;
    for (const f of forks) {
      turn += 1;
      fireTo(`agent:${f.id}`, {
        type: "turn_end",
        turn_id: `turn-${turn}`,
        outcome: { status: "completed" },
        ended_at: "2026-05-16T00:00:05Z",
      });
    }
    await settle();

    expect(order).toEqual(["start:load-1"]);
    gates[0]?.();
    await settle();
    expect(order).toEqual(["start:load-1", "end:load-1", "start:load-2"]);
    gates[1]?.();
    await settle();
    expect(order).toEqual([
      "start:load-1",
      "end:load-1",
      "start:load-2",
      "end:load-2",
      "start:load-3",
    ]);
    gates[2]?.();
    await settle();
    expect(order.filter((e) => e.startsWith("start:"))).toHaveLength(3);
  });

  it("queues a compaction refresh behind a branch read and keeps both results", async () => {
    // The collision the chain was built for, which the three-branch case does not
    // reach: a compaction's refresh enters through the freshness check and, if a
    // second compaction lands while it runs, requests one follow-up. Every read
    // replaces the whole overlay, so an older branch read landing last would
    // erase the recap a refresh had just fetched — and a dropped follow-up would
    // never fetch the second one.
    //
    // A previous version of this test passed without triggering a single
    // refresh. Three things now make it real: compactions are registered so
    // their turns carry the compaction kind the hook keys on; the initial
    // hydration stores a freshness baseline so a refresh can be admitted; and
    // each mocked read snapshots the disk *when it starts*, so a read that began
    // before a recap was written cannot return it.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const fork = {
      ...agent("00000000-0000-7000-8000-0000000000f9", PROJECT_1),
      name: "branch",
      forked_from_session: "00000000-0000-7000-8000-0000000000aa",
    };
    // A second branch whose first turn completes while the first read is still
    // running, so three reads contend at once. That is what makes this test
    // discriminate on serialization itself: a chain that only waits on the
    // *first* read still lets the second and third run together.
    const fork2 = {
      ...agent("00000000-0000-7000-8000-0000000000f8", PROJECT_1),
      name: "branch-2",
      forked_from_session: "00000000-0000-7000-8000-0000000000ab",
    };
    const compactor = agent(AGENT_2, PROJECT_1);
    const recap = (id: string, summary: string): ConversationItem => ({
      kind: "system_marker",
      id,
      agent_id: compactor.id,
      at: "2026-05-16T00:00:09Z",
      marker: { marker_kind: "compaction", summary, context_after: null },
    });
    const recapA = recap("marker-a", "first summary");
    const recapB = recap("marker-b", "second summary");

    // Every fingerprint fetch reports a new modification, so any refresh that
    // asks is admitted; `hydrateProject` stores the latest as the next baseline.
    let stamp = 0;
    const fingerprints = (): AgentSessionFingerprint[] => {
      stamp += 1;
      return [
        {
          agent_id: compactor.id,
          refresh_capable: true,
          fingerprint: { source_path: "/s", modified_at: `t${stamp}`, byte_len: stamp },
        },
      ];
    };
    let onDisk: ConversationItem[] = [];
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "project_session_fingerprints") return fingerprints();
      if (cmd === "load_project_conversation") {
        return { items: onDisk, agents: [] } satisfies ProjectConversation;
      }
      if (cmd === "compact_agent") return "00000000-0000-7000-8000-00000000c003";
      return undefined;
    });
    ws.agentsByProject[PROJECT_1] = [fork, fork2, compactor];
    await state.registerAgent(fork);
    await state.registerAgent(fork2);
    await state.registerAgent(compactor);
    await ws.hydrateProject(PROJECT_1);
    expect(ws.conversations[PROJECT_1]?.status).toBe("complete");
    ws.installForkHistoryRefresh();

    // From here every read is gated and snapshots the disk at start.
    const order: string[] = [];
    const gates: (() => void)[] = [];
    let seq = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      if (cmd === "project_session_fingerprints") return fingerprints();
      if (cmd === "load_project_conversation") {
        seq += 1;
        const id = `load-${seq}`;
        const snapshot = [...onDisk];
        order.push(`start:${id}`);
        await new Promise<void>((resolve) => gates.push(resolve));
        order.push(`end:${id}`);
        return { items: snapshot, agents: [] } satisfies ProjectConversation;
      }
      if (cmd === "compact_agent") return `00000000-0000-7000-8000-00000000c00${seq}`;
      return undefined;
    });

    let compaction = 0;
    /// Report a compaction finishing. `recapsOnCompletion` is what the harness has
    /// written to its session file by the time the terminal is emitted — always
    /// set *before* the event, because that is the real order: the CLI writes its
    /// recap, then reports the turn done.
    async function completeCompaction(recapsOnCompletion: ConversationItem[]): Promise<void> {
      onDisk = recapsOnCompletion;
      compaction += 1;
      const sendId = `00000000-0000-7000-8000-00000000d00${compaction}`;
      const pendingId = `00000000-0000-7000-8000-00000000e00${compaction}`;
      await state.dispatchCompaction(compactor.id, sendId, pendingId, "2026-05-16T00:00:05Z");
      const messageId = state.runtimes[compactor.id]?.pending_sends?.at(-1)?.message_id;
      expect(messageId).toBeDefined();
      fireTo(`agent:${compactor.id}`, {
        type: "turn_start",
        turn_id: `turn-compact-${compaction}`,
        message_id: messageId,
        send_id: sendId,
        started_at: "2026-05-16T00:00:06Z",
      });
      fireTo(`agent:${compactor.id}`, {
        type: "turn_end",
        turn_id: `turn-compact-${compaction}`,
        outcome: { status: "completed" },
        ended_at: "2026-05-16T00:00:07Z",
      });
      await settle();
    }

    // The branch's first turn completes, starting a read that sees no recap.
    fireTo(`agent:${fork.id}`, {
      type: "turn_end",
      turn_id: "turn-fork",
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:00:05Z",
    });
    await settle();
    expect(order).toEqual(["start:load-1"]);

    // The second branch completes too, queueing a second read, and a compaction
    // finishes: its refresh is admitted and queues third. Three reads now contend,
    // which is what makes the ordering assertion below discriminate — a chain that
    // only waited on the *first* read would let these two start together.
    fireTo(`agent:${fork2.id}`, {
      type: "turn_end",
      turn_id: "turn-fork-2",
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:00:05Z",
    });
    await completeCompaction([recapA]);
    expect(order).toEqual(["start:load-1"]);

    // Drain both branch reads. The refresh starts third and snapshots recap A —
    // recap B does not exist yet, on disk or anywhere.
    for (const i of [0, 1]) {
      gates[i]?.();
      await settle();
    }
    expect(order).toEqual([
      "start:load-1",
      "end:load-1",
      "start:load-2",
      "end:load-2",
      "start:load-3",
    ]);

    // A second compaction finishes while the refresh is still running. Its recap
    // is on disk before its terminal event — the real order — but *after* the
    // refresh took its snapshot, so no read that has already started can see it.
    // The follow-up this schedules is the only thing that can.
    await completeCompaction([recapA, recapB]);
    expect(order.filter((e) => e.startsWith("start:"))).toHaveLength(3);

    gates[2]?.();
    await settle();
    gates[3]?.();
    await settle();

    // Two assertions for two distinct regressions, **content first on purpose**.
    // Dropping the follow-up breaks both (there is one fewer read *and* recap B
    // never reaches the user), so if the ordering assertion ran first it would
    // fail first and hide which guarantee actually went. Asserting content first
    // means a dropped follow-up fails here, and a serialization regression — which
    // leaves content intact, since whichever read finishes last still sees both
    // recaps — fails only below. Each failure then names its own cause.
    expect(ws.conversations[PROJECT_1]?.items).toEqual([recapA, recapB]);
    expect(order).toEqual([
      "start:load-1",
      "end:load-1",
      "start:load-2",
      "end:load-2",
      "start:load-3",
      "end:load-3",
      "start:load-4",
      "end:load-4",
    ]);
  });

  it("does not reclaim attachments from a refresh", async () => {
    // Refreshes run long after agents are registered and can hold queued work,
    // so they must never reclaim. This drives a genuine compaction refresh and
    // asserts it happened — an assertion on the reclaim count alone would pass
    // if no refresh ever ran.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const compactor = agent(AGENT_1, PROJECT_1);
    let reclaims = 0;
    let loads = 0;
    let stamp = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      switch (cmd) {
        case "open_project":
          return { id: PROJECT_1, name: "p", created_at: "2026-05-16T00:00:00Z" };
        case "reclaim_project_attachments":
          reclaims += 1;
          return undefined;
        case "list_agents":
          return [compactor];
        case "project_session_fingerprints":
          stamp += 1;
          return [
            {
              agent_id: compactor.id,
              refresh_capable: true,
              fingerprint: { source_path: "/s", modified_at: `t${stamp}`, byte_len: stamp },
            },
          ] satisfies AgentSessionFingerprint[];
        case "load_project_conversation":
          loads += 1;
          return { items: [], agents: [] } satisfies ProjectConversation;
        case "compact_agent":
          return "00000000-0000-7000-8000-00000000c003";
        default:
          return undefined;
      }
    });
    await ws.activateProject(PROJECT_1);
    for (let i = 0; i < 20; i += 1) {
      await tick();
      await new Promise((r) => setTimeout(r, 1));
    }
    ws.installForkHistoryRefresh();
    expect(reclaims).toBe(1);
    const loadsBefore = loads;

    const sendId = "00000000-0000-7000-8000-00000000d001";
    await state.dispatchCompaction(
      compactor.id,
      sendId,
      "00000000-0000-7000-8000-00000000e001",
      "2026-05-16T00:00:05Z",
    );
    const messageId = state.runtimes[compactor.id]?.pending_sends?.at(-1)?.message_id;
    fireTo(`agent:${compactor.id}`, {
      type: "turn_start",
      turn_id: "turn-compact",
      message_id: messageId,
      send_id: sendId,
      started_at: "2026-05-16T00:00:06Z",
    });
    fireTo(`agent:${compactor.id}`, {
      type: "turn_end",
      turn_id: "turn-compact",
      outcome: { status: "completed" },
      ended_at: "2026-05-16T00:00:07Z",
    });
    await settle();

    expect(loads).toBeGreaterThan(loadsBefore);
    expect(reclaims).toBe(1);
  });
});

describe("attachment reclaim boundary", () => {
  it("finishes reclaiming before any of the project's agents are registered", async () => {
    // Reclaiming is only safe while no agent can receive a send, because a queued
    // send's attachment is referenced by neither the journal nor the compose
    // draft. Registering the agents is what makes them targetable, so the reclaim
    // must *complete* first — holding its promise unresolved is what proves the
    // ordering is enforced by an await rather than merely by statement order.
    const ws = await loadWorkspaceState();
    const seen: string[] = [];
    let releaseReclaim: () => void = () => {};
    const reclaimHeld = new Promise<void>((resolve) => (releaseReclaim = resolve));

    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      seen.push(cmd);
      switch (cmd) {
        case "open_project":
          return { id: PROJECT_1, name: "p", created_at: "2026-05-16T00:00:00Z" };
        case "reclaim_project_attachments":
          await reclaimHeld;
          return undefined;
        case "list_agents":
          return [agent(AGENT_1, PROJECT_1)];
        case "load_project_conversation":
          return { items: [], agents: [] } satisfies ProjectConversation;
        default:
          return undefined;
      }
    });

    const activation = ws.activateProject(PROJECT_1);
    for (let i = 0; i < 20; i += 1) {
      await tick();
      await new Promise((r) => setTimeout(r, 1));
    }

    expect(seen).toContain("reclaim_project_attachments");
    expect(seen).not.toContain("list_agents");

    releaseReclaim();
    await activation;
    expect(seen.indexOf("reclaim_project_attachments")).toBeLessThan(seen.indexOf("list_agents"));
  });

  it("declares the unsent draft's attachments so opening never deletes them", async () => {
    // The whole reason the parameter exists: the draft lives in this process's
    // localStorage, so an undeclared path is reclaimed and the restored chip
    // dangles at a deleted file.
    const compose = await import("./composeStore");
    compose._testing.reset();
    compose.setAttachments(PROJECT_1, [
      { path: "/staged/a.png", label: "a.png", original_name: "a.png", kind: "image" },
    ]);

    const ws = await loadWorkspaceState();
    let declared: unknown;
    invokeMock.mockImplementation(async (cmd: string, args?): Promise<unknown> => {
      switch (cmd) {
        case "open_project":
          return { id: PROJECT_1, name: "p", created_at: "2026-05-16T00:00:00Z" };
        case "reclaim_project_attachments":
          declared = args?.draftAttachments;
          return undefined;
        case "list_agents":
          return [];
        case "load_project_conversation":
          return { items: [], agents: [] } satisfies ProjectConversation;
        default:
          return undefined;
      }
    });

    await ws.activateProject(PROJECT_1);
    expect(declared).toEqual(["/staged/a.png"]);
  });

  it("never reclaims again on a refresh or a retry", async () => {
    // Both run long after agents are registered and can hold queued work, so
    // neither may reclaim. The backend refuses a second pass per process too;
    // this pins the frontend half.
    const ws = await loadWorkspaceState();
    let reclaims = 0;
    invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
      switch (cmd) {
        case "open_project":
          return { id: PROJECT_1, name: "p", created_at: "2026-05-16T00:00:00Z" };
        case "reclaim_project_attachments":
          reclaims += 1;
          return undefined;
        case "list_agents":
          return [];
        case "project_session_fingerprints":
          return [] satisfies AgentSessionFingerprint[];
        case "load_project_conversation":
          return { items: [], agents: [] } satisfies ProjectConversation;
        default:
          return undefined;
      }
    });

    await ws.activateProject(PROJECT_1);
    expect(reclaims).toBe(1);

    await ws.retryProjectHydration(PROJECT_1);
    await ws.activateProject(PROJECT_1);
    expect(reclaims).toBe(1);
  });
});

describe("desktop sync for another client's turn", () => {
  const REQUEST = "00000000-0000-7000-8000-0000000000e1";

  async function settle(): Promise<void> {
    for (let i = 0; i < 40; i += 1) {
      await tick();
      await new Promise((r) => setTimeout(r, 1));
    }
  }

  type Gate = { promise: Promise<void>; open: () => void };
  function gate(): Gate {
    let open = (): void => undefined;
    const promise = new Promise<void>((resolve) => {
      open = resolve;
    });
    return { promise, open };
  }

  type Backend = {
    roster: AgentRecord[];
    conversation?: Gate;
    runs?: Gate;
    /// Holds every `list_agents` read; each answers with the roster as it was
    /// when the read was issued, as a read the backend already served would.
    rosterReads?: Gate;
    failOpen?: string;
    /// `remove_agent` deletes the agent, then reports this error, as a save
    /// that failed after the record went does.
    failRemoveAfterDeleting?: string;
    /// `remove_agent` rejects with this and deletes nothing.
    failRemove?: string;
    failConversation?: boolean;
    projects?: ProjectListing[];
    /// Holds every `list_projects` read; each answers with the list as it was
    /// when the read was issued.
    projectReads?: Gate;
    pending?: { request_id: string; project_id: string }[];
  };

  function installBackend(backend: Backend): Backend {
    invokeMock.mockImplementation(
      async (cmd: string, args?: Record<string, unknown>): Promise<unknown> => {
        switch (cmd) {
          case "open_project":
            if (backend.failOpen !== undefined) throw new Error(backend.failOpen);
            return { id: PROJECT_2, name: "p", created_at: "2026-05-16T00:00:00Z" };
          case "list_agents": {
            const snapshot = backend.roster;
            await backend.rosterReads?.promise;
            return snapshot;
          }
          case "remove_agent":
            if (backend.failRemove !== undefined) throw new Error(backend.failRemove);
            backend.roster = backend.roster.filter((a) => a.id !== args?.agentId);
            if (backend.failRemoveAfterDeleting !== undefined) {
              throw new Error(backend.failRemoveAfterDeleting);
            }
            return undefined;
          case "rename_agent": {
            backend.roster = backend.roster.map((a) =>
              a.id === args?.agentId ? { ...a, name: args?.newName as string } : a,
            );
            return backend.roster.find((a) => a.id === args?.agentId);
          }
          case "reorder_agents": {
            const order = args?.agentIds as string[];
            return order.map((id) => backend.roster.find((a) => a.id === id)!);
          }
          case "desktop_pending_syncs":
            return backend.pending ?? [];
          case "project_session_fingerprints":
            return [];
          case "load_project_conversation":
            await backend.conversation?.promise;
            if (backend.failConversation === true) throw new Error("the history could not be read");
            return { items: [], agents: [] } satisfies ProjectConversation;
          case "list_workflow_runs":
            await backend.runs?.promise;
            return [];
          case "workspace_status":
            return { persistable: true };
          case "list_projects": {
            const snapshot = backend.projects ?? [];
            await backend.projectReads?.promise;
            return snapshot;
          }
          default:
            return undefined;
        }
      },
    );
    return backend;
  }

  function acks(): unknown[] {
    return invokeMock.mock.calls
      .filter(([cmd]) => cmd === "desktop_project_synced")
      .map(([, args]) => args);
  }

  function requestSync(projectId: string): void {
    fireTo("desktop_sync_project", { request_id: REQUEST, project_id: projectId });
  }

  beforeEach(() => {
    listenMock.mockImplementation(async (name: string, cb) => {
      listeners.set(name, cb);
      return vi.fn();
    });
  });

  describe("a request carrying a fork another client created", () => {
    const FORK = "00000000-0000-7000-8000-00000000000f";
    const SESSION = "00000000-0000-7000-8000-0000000000aa";

    // These cases assert on placement, and the file's shared `afterEach`
    // doesn't reset pane layout.
    beforeEach(async () => {
      const panes = await import("$lib/state/transcriptPanes.svelte");
      panes._testing.reset();
    });

    function claudeFork(): AgentRecord {
      return { ...agent(FORK, PROJECT_2), name: "agent-a-fork", forked_from_session: SESSION };
    }

    function codexFork(): AgentRecord {
      return { ...agent(FORK, PROJECT_2), name: "agent-a-fork", harness: "codex" };
    }

    function requestWithFork(requestId: string = REQUEST): void {
      fireTo("desktop_sync_project", {
        request_id: requestId,
        project_id: PROJECT_2,
        fork: { fork_id: FORK, source_agent_id: AGENT_1 },
      });
    }

    /// A backend whose `load_project_conversation` is counted, and whose
    /// `holdLoad`-th read waits for `hold`.
    function installHistoryBackend(
      roster: AgentRecord[],
      holdLoad: number,
      hold: Gate,
    ): () => number {
      let loads = 0;
      invokeMock.mockImplementation(async (cmd: string): Promise<unknown> => {
        switch (cmd) {
          case "open_project":
            return { id: PROJECT_2, name: "p", created_at: "2026-05-16T00:00:00Z" };
          case "list_agents":
            return roster;
          case "load_project_conversation": {
            loads += 1;
            if (loads === holdLoad) await hold.promise;
            return { items: [], agents: [] } satisfies ProjectConversation;
          }
          case "desktop_pending_syncs":
          case "project_session_fingerprints":
          case "list_workflow_runs":
          case "list_projects":
            return [];
          case "workspace_status":
            return { persistable: true };
          default:
            return undefined;
        }
      });
      return () => loads;
    }

    it("places the fork in an empty visible pane of a stored layout, leaving every other assignment and the minimized panes as they were, and arms the Claude cue", async () => {
      const ws = await loadWorkspaceState();
      const panes = await import("$lib/state/transcriptPanes.svelte");
      const source = agent(AGENT_1, PROJECT_2);
      const other = agent(AGENT_2, PROJECT_2);
      const before = [source.id, other.id];
      const empty = panes.createEmptyPane(PROJECT_2, before);
      const minimized = panes.createEmptyPane(PROJECT_2, before);
      panes.minimizePane(PROJECT_2, before, minimized);
      installBackend({ roster: [source, other, claudeFork()] });
      await ws.installDesktopSync();

      requestWithFork();
      await settle();

      const rosterIds = [source.id, other.id, FORK];
      const layout = panes.layoutFor(PROJECT_2, rosterIds);
      expect(panes.paneOfAgent(PROJECT_2, rosterIds, FORK)?.id).toBe(empty);
      expect(panes.paneOfAgent(PROJECT_2, rosterIds, source.id)?.members).toEqual(before);
      expect(layout.minimized).toEqual([minimized]);
      expect(layout.maximized).toBeNull();
      expect(acks()).toEqual([
        { requestId: REQUEST, result: { status: "ready", listening_agents: rosterIds } },
      ]);
      expect(ws.isAwaitingForkHistory(FORK)).toBe(true);
    });

    it("makes a new pane when no visible pane is empty, without changing which pane is maximized", async () => {
      // Background work never changes what the user is looking at: the
      // user's own fork becomes the focused pane, an orchestrator's does not.
      const ws = await loadWorkspaceState();
      const panes = await import("$lib/state/transcriptPanes.svelte");
      const source = agent(AGENT_1, PROJECT_2);
      const before = [source.id];
      const focused = panes.layoutFor(PROJECT_2, before).panes[0]!.id;
      panes.maximizePane(PROJECT_2, before, focused);
      installBackend({ roster: [source, claudeFork()] });
      await ws.installDesktopSync();

      requestWithFork();
      await settle();

      const rosterIds = [source.id, FORK];
      const layout = panes.layoutFor(PROJECT_2, rosterIds);
      const forkPane = panes.paneOfAgent(PROJECT_2, rosterIds, FORK);
      expect(forkPane).not.toBeNull();
      expect(forkPane?.id).not.toBe(focused);
      expect(forkPane?.members).toEqual([FORK]);
      expect(panes.paneOfAgent(PROJECT_2, rosterIds, source.id)?.members).toEqual([source.id]);
      expect(layout.maximized).toBe(focused);
      expect(layout.panes).toHaveLength(2);
    });

    it("carried twice, also by two overlapping handlers, places the fork once", async () => {
      const ws = await loadWorkspaceState();
      const panes = await import("$lib/state/transcriptPanes.svelte");
      const source = agent(AGENT_1, PROJECT_2);
      const SECOND = "00000000-0000-7000-8000-0000000000e2";
      installBackend({ roster: [source, claudeFork()] });
      await ws.installDesktopSync();

      requestWithFork();
      requestWithFork(SECOND);
      await settle();
      requestWithFork("00000000-0000-7000-8000-0000000000e3");
      await settle();

      const rosterIds = [source.id, FORK];
      const layout = panes.layoutFor(PROJECT_2, rosterIds);
      expect(layout.panes).toHaveLength(2);
      expect(layout.panes.filter((p) => p.members.includes(FORK))).toHaveLength(1);
      expect(panes.paneOfAgent(PROJECT_2, rosterIds, source.id)?.members).toEqual([source.id]);
      expect(acks()).toHaveLength(3);
    });

    it("moves a fork a roster refresh had dropped beside its source into its own pane", async () => {
      const ws = await loadWorkspaceState();
      const panes = await import("$lib/state/transcriptPanes.svelte");
      const source = agent(AGENT_1, PROJECT_2);
      const rosterIds = [source.id, FORK];
      // The unified default puts every roster agent, the fork included, in
      // the one pane: every inherited message shown twice.
      expect(panes.layoutFor(PROJECT_2, rosterIds).panes[0]?.members).toEqual(rosterIds);
      installBackend({ roster: [source, claudeFork()] });
      await ws.installDesktopSync();

      requestWithFork();
      await settle();

      const forkPane = panes.paneOfAgent(PROJECT_2, rosterIds, FORK);
      const sourcePane = panes.paneOfAgent(PROJECT_2, rosterIds, source.id);
      expect(forkPane?.id).not.toBe(sourcePane?.id);
      expect(sourcePane?.members).toEqual([source.id]);
      expect(forkPane?.members).toEqual([FORK]);
    });

    it("works on the fork's current record: a rename between attempts keeps its name, and a removed fork is not restored", async () => {
      const ws = await loadWorkspaceState();
      const panes = await import("$lib/state/transcriptPanes.svelte");
      const source = agent(AGENT_1, PROJECT_2);
      const renamed = { ...claudeFork(), name: "aside" };
      const backend = installBackend({ roster: [source, renamed] });
      await ws.installDesktopSync();

      requestWithFork();
      await settle();
      expect(ws.agentsByProject[PROJECT_2]?.find((a) => a.id === FORK)?.name).toBe("aside");
      expect(panes.paneOfAgent(PROJECT_2, [source.id, FORK], FORK)).not.toBeNull();

      // The user removes the fork in the window, as only the window can.
      await ws.removeAgent(FORK);
      backend.roster = [source];
      requestWithFork("00000000-0000-7000-8000-0000000000e2");
      await settle();
      expect(ws.agentsByProject[PROJECT_2]?.map((a) => a.id)).toEqual([source.id]);
      expect(panes.paneOfAgent(PROJECT_2, [source.id], FORK)).toBeNull();
      expect(acks().at(-1)).toEqual({
        requestId: "00000000-0000-7000-8000-0000000000e2",
        result: { status: "ready", listening_agents: [source.id] },
      });
    });

    it("reads a Codex fork's earlier conversation before answering ready, when the project was loaded before the request", async () => {
      // A load that was running or done before the request may predate the
      // fork, so the fork's own read is still needed.
      const ws = await loadWorkspaceState();
      const source = agent(AGENT_1, PROJECT_2);
      const hold = gate();
      // The project's own load answers at once; the fork's read waits.
      const loads = installHistoryBackend([source, codexFork()], 2, hold);
      await ws.activateProject(PROJECT_2);
      expect(loads()).toBe(1);
      await ws.installDesktopSync();

      requestWithFork();
      await settle();
      expect(loads()).toBe(2);
      expect(acks()).toEqual([]);

      hold.open();
      await settle();
      expect(acks()).toEqual([
        { requestId: REQUEST, result: { status: "ready", listening_agents: [source.id, FORK] } },
      ]);
      expect(loads()).toBe(2);
    });

    it("reads the project once when the request itself opens it: that load already holds the fork's earlier conversation", async () => {
      const ws = await loadWorkspaceState();
      const source = agent(AGENT_1, PROJECT_2);
      const loads = installHistoryBackend([source, codexFork()], 0, gate());
      await ws.installDesktopSync();

      requestWithFork();
      await settle();

      expect(loads()).toBe(1);
      expect(acks()).toEqual([
        { requestId: REQUEST, result: { status: "ready", listening_agents: [source.id, FORK] } },
      ]);
      expect(ws.isAwaitingForkHistory(FORK)).toBe(false);
    });

    it("two requests overlapping the project's first load still read it once", async () => {
      const ws = await loadWorkspaceState();
      const panes = await import("$lib/state/transcriptPanes.svelte");
      const source = agent(AGENT_1, PROJECT_2);
      const hold = gate();
      const loads = installHistoryBackend([source, codexFork()], 1, hold);
      await ws.installDesktopSync();
      const SECOND = "00000000-0000-7000-8000-0000000000e2";

      requestWithFork();
      requestWithFork(SECOND);
      await settle();
      expect(loads()).toBe(1);
      expect(acks()).toEqual([]);

      hold.open();
      await settle();
      expect(loads()).toBe(1);
      expect(acks().map((a) => (a as { requestId: string }).requestId)).toEqual([REQUEST, SECOND]);
      const rosterIds = [source.id, FORK];
      expect(panes.layoutFor(PROJECT_2, rosterIds).panes).toHaveLength(2);
      expect(panes.paneOfAgent(PROJECT_2, rosterIds, FORK)?.members).toEqual([FORK]);
    });

    it("does not read a Codex fork's earlier conversation while the fork has a turn running", async () => {
      const ws = await loadWorkspaceState();
      const state = await loadAgentState();
      const source = agent(AGENT_1, PROJECT_2);
      const fork = codexFork();
      const loads = installHistoryBackend([source, fork], 0, gate());
      await ws.installDesktopSync();
      // The fork is already registered and mid-reply when the request arrives.
      await state.registerAgent(fork);
      fireTo(`agent:${FORK}`, {
        type: "turn_start",
        turn_id: "turn-fork-1",
        send_id: "send-fork-1",
        started_at: "2026-05-16T00:00:03Z",
      });
      expect(state.runtimes[FORK]?.run_status).toBe("processing");

      requestWithFork();
      await settle();

      expect(loads()).toBe(1);
      expect(acks()).toEqual([
        { requestId: REQUEST, result: { status: "ready", listening_agents: [source.id, FORK] } },
      ]);
    });

    it("a retry whose request overlaps the first handler's read neither reads nor places again", async () => {
      // The first request's handler keeps running past the backend's
      // deadline; the retry carries the same fork while that read is in
      // flight. The project was loaded before, so the fork's read is needed.
      const ws = await loadWorkspaceState();
      const panes = await import("$lib/state/transcriptPanes.svelte");
      const source = agent(AGENT_1, PROJECT_2);
      const hold = gate();
      const loads = installHistoryBackend([source, codexFork()], 2, hold);
      await ws.activateProject(PROJECT_2);
      await ws.installDesktopSync();
      const SECOND = "00000000-0000-7000-8000-0000000000e2";

      requestWithFork();
      await settle();
      expect(loads()).toBe(2);
      requestWithFork(SECOND);
      await settle();
      expect(loads()).toBe(2);
      expect(acks()).toEqual([]);

      hold.open();
      await settle();
      expect(acks().map((a) => (a as { requestId: string }).requestId)).toEqual([REQUEST, SECOND]);
      const rosterIds = [source.id, FORK];
      expect(panes.layoutFor(PROJECT_2, rosterIds).panes).toHaveLength(2);
      expect(panes.paneOfAgent(PROJECT_2, rosterIds, FORK)?.members).toEqual([FORK]);
      expect(loads()).toBe(2);
    });
  });

  it("loads a project the window has not opened without selecting it, and answers once its history has loaded", async () => {
    const ws = await loadWorkspaceState();
    const conversation = gate();
    installBackend({ roster: [agent(AGENT_1, PROJECT_2)], conversation });
    await ws.installDesktopSync();
    ws.selection.activeProjectId = PROJECT_1;

    requestSync(PROJECT_2);
    await settle();
    expect(ws.agentsByProject[PROJECT_2]?.map((a) => a.id)).toEqual([AGENT_1]);
    expect(acks()).toEqual([]);

    conversation.open();
    await settle();
    expect(acks()).toEqual([
      { requestId: REQUEST, result: { status: "ready", listening_agents: [AGENT_1] } },
    ]);
    expect(ws.selection.activeProjectId).toBe(PROJECT_1);
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "set_active_project")).toBe(false);
  });

  it("prepares two projects for two orchestrators at once, each with its own agents, without changing the selection", async () => {
    const ws = await loadWorkspaceState();
    const PROJECT_3 = "00000000-0000-7000-8000-0000000000f3";
    const FIRST = "00000000-0000-7000-8000-0000000000e2";
    const SECOND = "00000000-0000-7000-8000-0000000000e3";
    const histories: Record<string, Gate> = { [PROJECT_2]: gate(), [PROJECT_3]: gate() };
    const rosters: Record<string, AgentRecord[]> = {
      [PROJECT_2]: [agent(AGENT_1, PROJECT_2)],
      [PROJECT_3]: [agent(AGENT_2, PROJECT_3)],
    };
    invokeMock.mockImplementation(
      async (cmd: string, args?: Record<string, unknown>): Promise<unknown> => {
        const projectId = args?.projectId as string;
        switch (cmd) {
          case "open_project":
            return { id: projectId, name: projectId, created_at: "2026-05-16T00:00:00Z" };
          case "list_agents":
            return rosters[projectId] ?? [];
          case "desktop_pending_syncs":
          case "project_session_fingerprints":
          case "list_workflow_runs":
          case "list_projects":
            return [];
          case "load_project_conversation":
            await histories[projectId]?.promise;
            return { items: [], agents: [] } satisfies ProjectConversation;
          case "workspace_status":
            return { persistable: true };
          default:
            return undefined;
        }
      },
    );
    await ws.installDesktopSync();
    ws.selection.activeProjectId = PROJECT_1;

    fireTo("desktop_sync_project", { request_id: FIRST, project_id: PROJECT_2 });
    fireTo("desktop_sync_project", { request_id: SECOND, project_id: PROJECT_3 });
    await settle();
    // Both are being prepared at once: each project's own agents are
    // registered while both histories are still loading.
    expect(ws.agentsByProject[PROJECT_2]?.map((a) => a.id)).toEqual([AGENT_1]);
    expect(ws.agentsByProject[PROJECT_3]?.map((a) => a.id)).toEqual([AGENT_2]);
    expect(acks()).toEqual([]);

    // The second project finishing first answers only its own request.
    histories[PROJECT_3]!.open();
    await settle();
    expect(acks()).toEqual([
      { requestId: SECOND, result: { status: "ready", listening_agents: [AGENT_2] } },
    ]);

    histories[PROJECT_2]!.open();
    await settle();
    expect(acks()).toEqual([
      { requestId: SECOND, result: { status: "ready", listening_agents: [AGENT_2] } },
      { requestId: FIRST, result: { status: "ready", listening_agents: [AGENT_1] } },
    ]);
    expect(ws.selection.activeProjectId).toBe(PROJECT_1);
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "set_active_project")).toBe(false);
  });

  it("waits for a loaded project's history load that is still running", async () => {
    const ws = await loadWorkspaceState();
    const conversation = gate();
    installBackend({ roster: [agent(AGENT_1, PROJECT_2)], conversation });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");

    requestSync(PROJECT_2);
    await settle();
    expect(acks()).toEqual([]);

    conversation.open();
    await settle();
    expect(acks()).toHaveLength(1);
  });

  it("waits for one agent's history reread, so the turn cannot start while its file is read", async () => {
    // A Retry, an attach, or a new Codex fork rereads the agent's history. A
    // reply that starts during that read can show twice, so the compose box
    // waits for it; another client's turn has to wait too.
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const backend = installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await vi.waitFor(() => expect(ws.conversations[PROJECT_2]?.status).toBe("complete"));

    const reread = gate();
    backend.conversation = reread;
    const attaching = ws.loadAttachedAgentHistory(AGENT_1);
    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("loading");

    requestSync(PROJECT_2);
    await settle();
    expect(acks()).toEqual([]);

    reread.open();
    await attaching;
    await settle();
    expect(state.runtimes[AGENT_1]?.hydration_status).toBe("complete");
    expect(acks()).toEqual([
      { requestId: REQUEST, result: { status: "ready", listening_agents: [AGENT_1] } },
    ]);
  });

  it("waits for the project's workflow channel", async () => {
    const ws = await loadWorkspaceState();
    const runs = gate();
    installBackend({ roster: [agent(AGENT_1, PROJECT_2)], runs });
    await ws.installDesktopSync();

    requestSync(PROJECT_2);
    await settle();
    expect(acks()).toEqual([]);

    runs.open();
    await settle();
    expect(acks()).toHaveLength(1);
  });

  it("reports an agent the window could not subscribe to", async () => {
    const ws = await loadWorkspaceState();
    installBackend({ roster: [agent(AGENT_1, PROJECT_2), agent(AGENT_2, PROJECT_2)] });
    listenMock.mockImplementation(async (name: string, cb) => {
      if (name === `agent:${AGENT_2}`) throw new Error("channel unavailable");
      listeners.set(name, cb);
      return vi.fn();
    });
    await ws.installDesktopSync();

    requestSync(PROJECT_2);
    await settle();
    expect(acks()).toEqual([
      { requestId: REQUEST, result: { status: "ready", listening_agents: [AGENT_1] } },
    ]);
  });

  it("answers ready after a history load that failed: nothing is left in flight", async () => {
    const ws = await loadWorkspaceState();
    installBackend({ roster: [agent(AGENT_1, PROJECT_2)], failConversation: true });
    await ws.installDesktopSync();

    requestSync(PROJECT_2);
    await settle();
    expect(ws.conversations[PROJECT_2]?.status).toBe("failed");
    expect(acks()).toEqual([
      { requestId: REQUEST, result: { status: "ready", listening_agents: [AGENT_1] } },
    ]);
  });

  it("answers with the error when the project cannot be opened", async () => {
    const ws = await loadWorkspaceState();
    installBackend({ roster: [], failOpen: "locked by another Switchboard" });
    await ws.installDesktopSync();

    requestSync(PROJECT_2);
    await settle();
    expect(acks()).toEqual([
      {
        requestId: REQUEST,
        result: { status: "failed", message: "locked by another Switchboard" },
      },
    ]);
  });

  it("picks up an agent created and one renamed by another client, through the sync", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const backend = installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();

    backend.roster = [{ ...agent(AGENT_1, PROJECT_2), name: "renamed" }, agent(AGENT_2, PROJECT_2)];
    requestSync(PROJECT_2);
    await settle();

    expect(ws.agentsByProject[PROJECT_2]?.map((a) => [a.id, a.name])).toEqual([
      [AGENT_1, "renamed"],
      [AGENT_2, "agent-b"],
    ]);
    expect(state._testing.hasListener(AGENT_2)).toBe(true);
    expect(acks()).toHaveLength(1);
  });

  it("picks up an agent created and one renamed by another client, through a roster notice", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const backend = installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();

    backend.roster = [{ ...agent(AGENT_1, PROJECT_2), name: "renamed" }, agent(AGENT_2, PROJECT_2)];
    fireTo("desktop_roster_changed", { project_id: PROJECT_2 });
    await settle();

    expect(ws.agentsByProject[PROJECT_2]?.map((a) => [a.id, a.name])).toEqual([
      [AGENT_1, "renamed"],
      [AGENT_2, "agent-b"],
    ]);
    expect(state._testing.hasListener(AGENT_2)).toBe(true);
    expect(acks()).toEqual([]);
  });

  it("drops an agent another client removed, through a roster notice", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const backend = installBackend({
      roster: [agent(AGENT_1, PROJECT_2), agent(AGENT_2, PROJECT_2)],
    });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();
    expect(state._testing.hasListener(AGENT_2)).toBe(true);

    backend.roster = [agent(AGENT_1, PROJECT_2)];
    fireTo("desktop_roster_changed", { project_id: PROJECT_2 });
    await settle();

    expect(ws.agentsByProject[PROJECT_2]?.map((a) => a.id)).toEqual([AGENT_1]);
    expect(state._testing.hasListener(AGENT_2)).toBe(false);
    expect(state._testing.hasListener(AGENT_1)).toBe(true);
  });

  it("drops an agent whose removal failed after its record was deleted", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend({
      roster: [agent(AGENT_1, PROJECT_2), agent(AGENT_2, PROJECT_2)],
      failRemoveAfterDeleting: "the agent was removed, but saving the change failed",
    });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();

    // The agent is gone, so the removal resolves; the error becomes a warning.
    await ws.removeAgent(AGENT_2);

    expect(ws.agentsByProject[PROJECT_2]?.map((a) => a.id)).toEqual([AGENT_1]);
    expect(state._testing.hasListener(AGENT_2)).toBe(false);
    expect(ws.agentRemovalWarnings).toEqual([
      {
        agentId: AGENT_2,
        name: "agent-b",
        message: "the agent was removed, but saving the change failed",
      },
    ]);
    ws.dismissAgentRemovalWarning(AGENT_2);
    expect(ws.agentRemovalWarnings).toEqual([]);
  });

  it("a removal that failed with the agent still listed rejects and warns of nothing", async () => {
    const ws = await loadWorkspaceState();
    const backend = installBackend({
      roster: [agent(AGENT_1, PROJECT_2), agent(AGENT_2, PROJECT_2)],
    });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();
    backend.failRemove = "registry locked";

    await expect(ws.removeAgent(AGENT_2)).rejects.toThrow("registry locked");

    expect(backend.roster.map((a) => a.id)).toEqual([AGENT_1, AGENT_2]);
    expect(ws.agentsByProject[PROJECT_2]?.map((a) => a.id)).toEqual([AGENT_1, AGENT_2]);
    expect(ws.agentRemovalWarnings).toEqual([]);
  });

  it("ignores a roster notice for a project the window has not loaded", async () => {
    const ws = await loadWorkspaceState();
    installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();

    fireTo("desktop_roster_changed", { project_id: PROJECT_2 });
    await settle();

    expect(ws.agentsByProject[PROJECT_2]).toBeUndefined();
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "list_agents")).toBe(false);
  });

  it("re-reads the project list when another client creates a project", async () => {
    const ws = await loadWorkspaceState();
    installBackend({
      roster: [],
      projects: [project(PROJECT_3, "2026-05-16T00:00:00Z")],
    });
    await ws.installDesktopSync();

    fireTo("projects_changed", null);
    await settle();

    expect(ws.projects.list.map((p) => p.id)).toEqual([PROJECT_3]);
  });

  it("reads the project list again when a change arrives while a re-read is in flight", async () => {
    const ws = await loadWorkspaceState();
    const reads = gate();
    const active = project(PROJECT_3, "2026-05-16T00:00:00Z");
    const backend = installBackend({ roster: [], projects: [active], projectReads: reads });
    await ws.installDesktopSync();
    const listReads = (): number =>
      invokeMock.mock.calls.filter(([cmd]) => cmd === "list_projects").length;
    const before = listReads();

    fireTo("projects_changed", null);
    await settle();
    backend.projects = [{ ...active, archived: true }];
    fireTo("projects_changed", null);
    await settle();
    reads.open();
    await settle();

    expect(listReads()).toBe(before + 2);
    expect(ws.projects.list.map((p) => p.archived)).toEqual([true]);
  });

  it("re-reads a loaded project's runs when another client dismisses one", async () => {
    const ws = await loadWorkspaceState();
    installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();
    const before = invokeMock.mock.calls.filter(([cmd]) => cmd === "list_workflow_runs").length;

    fireTo("desktop_runs_changed", { project_id: PROJECT_2 });
    await settle();

    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "list_workflow_runs")).toHaveLength(
      before + 1,
    );
  });

  function holdListen(channel: string): Gate & { unlisten: ReturnType<typeof vi.fn> } {
    const held = gate();
    const unlisten = vi.fn();
    listenMock.mockImplementation(async (name: string, cb) => {
      if (name === channel) {
        await held.promise;
        listeners.set(name, cb);
        return unlisten;
      }
      listeners.set(name, cb);
      return vi.fn();
    });
    return { ...held, unlisten };
  }

  it("waits for a slow agent subscription in a project's first load", async () => {
    const ws = await loadWorkspaceState();
    installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();
    const listening = holdListen(`agent:${AGENT_1}`);

    requestSync(PROJECT_2);
    await settle();
    expect(acks()).toEqual([]);

    listening.open();
    await settle();
    expect(acks()).toEqual([
      { requestId: REQUEST, result: { status: "ready", listening_agents: [AGENT_1] } },
    ]);
  });

  it("waits for a slow subscription to an agent another client created after the load", async () => {
    const ws = await loadWorkspaceState();
    const backend = installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();
    backend.roster = [...backend.roster, agent(AGENT_2, PROJECT_2)];
    const listening = holdListen(`agent:${AGENT_2}`);

    requestSync(PROJECT_2);
    await settle();
    expect(acks()).toEqual([]);

    listening.open();
    await settle();
    expect(acks()).toEqual([
      { requestId: REQUEST, result: { status: "ready", listening_agents: [AGENT_1, AGENT_2] } },
    ]);
  });

  it("an agent removed while a roster read is in flight does not come back", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const backend = installBackend({
      roster: [agent(AGENT_1, PROJECT_2), agent(AGENT_2, PROJECT_2)],
    });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();

    backend.rosterReads = gate();
    fireTo("desktop_roster_changed", { project_id: PROJECT_2 });
    await settle();
    await ws.removeAgent(AGENT_2);
    const held = backend.rosterReads;
    backend.rosterReads = undefined;
    held.open();
    await settle();

    expect(ws.agentsByProject[PROJECT_2]?.map((a) => a.id)).toEqual([AGENT_1]);
    expect(state._testing.hasListener(AGENT_2)).toBe(false);
  });

  it("a rename made while a roster read is in flight is not reverted", async () => {
    const ws = await loadWorkspaceState();
    const backend = installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();

    backend.rosterReads = gate();
    fireTo("desktop_roster_changed", { project_id: PROJECT_2 });
    await settle();
    await ws.renameAgent(AGENT_1, "critic");
    const held = backend.rosterReads;
    backend.rosterReads = undefined;
    held.open();
    await settle();

    expect(ws.agentsByProject[PROJECT_2]?.map((a) => a.name)).toEqual(["critic"]);
  });

  it("a project deleted while a new agent subscribes gets neither its roster nor the listener back", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const backend = installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();
    backend.roster = [...backend.roster, agent(AGENT_2, PROJECT_2)];
    const listening = holdListen(`agent:${AGENT_2}`);

    fireTo("desktop_roster_changed", { project_id: PROJECT_2 });
    await settle();
    await ws.deleteProject(PROJECT_2);
    listening.open();
    await settle();

    expect(ws.agentsByProject[PROJECT_2]).toBeUndefined();
    expect(state._testing.hasListener(AGENT_2)).toBe(false);
    expect(listening.unlisten).toHaveBeenCalled();
  });

  it("a reorder that lands after another client added an agent keeps that agent", async () => {
    const ws = await loadWorkspaceState();
    const backend = installBackend({
      roster: [agent(AGENT_1, PROJECT_2), agent(AGENT_2, PROJECT_2)],
    });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();
    const AGENT_3 = "00000000-0000-7000-8000-00000000000c";
    backend.roster = [...backend.roster, agent(AGENT_3, PROJECT_2)];

    await ws.reorderAgents(PROJECT_2, [AGENT_2, AGENT_1]);
    await settle();

    expect(ws.agentsByProject[PROJECT_2]?.map((a) => a.id)).toEqual([AGENT_2, AGENT_1, AGENT_3]);
  });

  it("answers a request emitted before the window was listening", async () => {
    const ws = await loadWorkspaceState();
    installBackend({
      roster: [agent(AGENT_1, PROJECT_2)],
      pending: [{ request_id: REQUEST, project_id: PROJECT_2 }],
    });

    await ws.installDesktopSync();
    await settle();

    expect(acks()).toEqual([
      { requestId: REQUEST, result: { status: "ready", listening_agents: [AGENT_1] } },
    ]);
  });

  it("answers a request once when it arrives both as the event and as waiting", async () => {
    const ws = await loadWorkspaceState();
    installBackend({
      roster: [agent(AGENT_1, PROJECT_2)],
      pending: [{ request_id: REQUEST, project_id: PROJECT_2 }],
    });

    await ws.installDesktopSync();
    requestSync(PROJECT_2);
    await settle();

    expect(acks()).toHaveLength(1);
  });

  function listensTo(channel: string): number {
    return listenMock.mock.calls.filter(([name]) => name === channel).length;
  }

  it("a project deleted while the window prepares it for a turn answers failed and sets nothing up", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const backend = installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();
    expect(await ws.activateProject(PROJECT_2)).toBe("activated");
    await settle();
    backend.roster = [...backend.roster, agent(AGENT_2, PROJECT_2)];
    const listening = holdListen(`agent:${AGENT_2}`);
    const workflowListens = listensTo(`workflow:${PROJECT_2}`);

    requestSync(PROJECT_2);
    await settle();
    await ws.deleteProject(PROJECT_2);
    listening.open();
    await settle();

    expect(acks()).toEqual([
      {
        requestId: REQUEST,
        result: {
          status: "failed",
          message: "the project was removed while the window was loading it",
        },
      },
    ]);
    expect(ws.agentsByProject[PROJECT_2]).toBeUndefined();
    expect(state._testing.hasListener(AGENT_2)).toBe(false);
    expect(listensTo(`workflow:${PROJECT_2}`)).toBe(workflowListens);
  });

  it("a project deleted during its first background load is not brought back", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    installBackend({ roster: [agent(AGENT_1, PROJECT_2)] });
    await ws.installDesktopSync();
    const listening = holdListen(`agent:${AGENT_1}`);
    const workflowListens = listensTo(`workflow:${PROJECT_2}`);

    requestSync(PROJECT_2);
    await settle();
    await ws.deleteProject(PROJECT_2);
    listening.open();
    await settle();

    expect(acks()).toEqual([
      {
        requestId: REQUEST,
        result: {
          status: "failed",
          message: "the project was removed while the window was loading it",
        },
      },
    ]);
    expect(ws.agentsByProject[PROJECT_2]).toBeUndefined();
    expect(ws.conversations[PROJECT_2]).toBeUndefined();
    expect(state._testing.hasListener(AGENT_1)).toBe(false);
    expect(listening.unlisten).toHaveBeenCalled();
    expect(listensTo(`workflow:${PROJECT_2}`)).toBe(workflowListens);
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "load_project_conversation")).toBe(false);
  });

  it("a history read queued when its project is deleted writes nothing", async () => {
    const ws = await loadWorkspaceState();
    const state = await loadAgentState();
    const conversation = gate();
    installBackend({ roster: [agent(AGENT_1, PROJECT_2)], conversation });
    await ws.installDesktopSync();
    requestSync(PROJECT_2);
    await settle();

    await ws.deleteProject(PROJECT_2);
    conversation.open();
    await settle();

    expect(ws.conversations[PROJECT_2]).toBeUndefined();
    expect(state.transcripts[AGENT_1]).toBeUndefined();
  });
});
