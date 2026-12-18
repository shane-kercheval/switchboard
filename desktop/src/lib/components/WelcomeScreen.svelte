<script lang="ts">
  import { Bot, FolderOpen, Plug } from "@lucide/svelte";
  import Button from "$lib/components/ui/Button.svelte";
  import GettingStarted from "$lib/components/GettingStarted.svelte";

  let {
    onAddProject,
    onOpenMcpSettings,
  }: { onAddProject: () => void; onOpenMcpSettings: () => void } = $props();
</script>

<div class="mx-auto flex w-full max-w-xl flex-col gap-8">
  <header class="flex flex-col items-center gap-3 text-center">
    <h1 class="text-fg text-3xl font-semibold">Switchboard</h1>
    <p class="text-muted text-sm leading-relaxed">
      Orchestrate Claude Code, Codex, and Antigravity agents. Send one message to several agents,
      pass replies between them, and run saved workflows and prompts.
    </p>
    <Button data-testid="welcome-add-project" onclick={onAddProject} class="mt-1">
      Add project
    </Button>
  </header>

  <ul class="flex flex-col gap-6">
    <li class="flex gap-3">
      <FolderOpen
        size={18}
        strokeWidth={1.8}
        aria-hidden="true"
        class="text-muted mt-0.5 shrink-0"
      />
      <div class="flex min-w-0 flex-col gap-1">
        <p class="text-fg text-sm font-medium">Start with a project</p>
        <p class="text-muted text-sm leading-relaxed">
          A project is a folder the agents work in, usually a repo. Switchboard saves nothing in
          that folder, and one folder can have several projects.
        </p>
      </div>
    </li>
    <li class="flex gap-3">
      <Bot size={18} strokeWidth={1.8} aria-hidden="true" class="text-muted mt-0.5 shrink-0" />
      <div class="flex min-w-0 flex-col gap-1">
        <p class="text-fg text-sm font-medium">Agents are your CLIs</p>
        <p class="text-muted text-sm leading-relaxed">
          An agent is one CLI session with its own conversation. Switchboard runs the CLIs you
          already installed and signed in to, and a project can have several agents working in the
          same files.
        </p>
      </div>
    </li>
    <li class="flex gap-3">
      <Plug size={18} strokeWidth={1.8} aria-hidden="true" class="text-muted mt-0.5 shrink-0" />
      <div class="flex min-w-0 flex-col gap-1">
        <p class="text-fg text-sm font-medium">Let an agent orchestrate</p>
        <p class="text-muted text-sm leading-relaxed">
          With the MCP server on, an agent you already use, such as Claude Code, can create agents
          here, send them messages, and run workflows. Everything it sends appears in this window.
        </p>
        <Button
          size="sm"
          data-testid="welcome-mcp-settings"
          onclick={onOpenMcpSettings}
          class="mt-1 self-start"
        >
          Set up the MCP server
        </Button>
      </div>
    </li>
    <GettingStarted />
  </ul>
</div>
