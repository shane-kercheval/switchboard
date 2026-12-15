import { forkAgent } from "$lib/api";
import type { AgentId, AgentRecord } from "$lib/types";

export async function placeRegisteredFork(sourceId: AgentId): Promise<AgentRecord> {
  const workspace = await import("$lib/state/workspace.svelte");
  const state = await import("$lib/state/index.svelte");
  const panes = await import("$lib/state/transcriptPanes.svelte");
  const fork = await forkAgent(sourceId);
  await state.registerAgent(fork);
  workspace.addAgentToProjectRoster(fork);
  await workspace._testing.placeCarriedFork(
    fork.project_id,
    { fork_id: fork.id, source_agent_id: sourceId },
    false,
  );
  const ids = (workspace.agentsByProject[fork.project_id] ?? []).map((agent) => agent.id);
  const pane = panes.paneOfAgent(fork.project_id, ids, fork.id);
  if (pane !== null) panes.revealPane(fork.project_id, ids, pane.id);
  return fork;
}
