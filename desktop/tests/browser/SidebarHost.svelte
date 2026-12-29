<script lang="ts">
  import Sidebar from "$lib/components/Sidebar.svelte";
  import type { AgentRecord } from "$lib/types";

  // Wraps Sidebar so browser specs can mount it with real WebKit layout.
  // The sidebar is a fixed-width `<aside>` that sizes its own children off the
  // height it is given, so the wrapper is a **row** flex container of fixed
  // height — the shape the app puts it in. A column wrapper would let the aside
  // grow to its content instead of stretching, and then nothing inside it ever
  // overflows: the roster's scroll container and anything pinned below it would
  // measure as if the panel were unbounded.
  //
  // `dockRight` puts it against the window's right edge, as the app does, for a
  // spec about what opens beside it.
  let {
    projectId,
    agents,
    dockRight = false,
  }: { projectId: string; agents: AgentRecord[]; dockRight?: boolean } = $props();
</script>

<div
  style="height: 600px; display: flex; flex-direction: row;"
  style:justify-content={dockRight ? "flex-end" : undefined}
>
  <Sidebar {projectId} {agents} />
</div>
