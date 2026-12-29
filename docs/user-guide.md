# Using Switchboard

This guide describes how to work in Switchboard's window: projects and agents, sending and forwarding messages, prompts and workflows, the transcript, the Git view, and notifications. To install Switchboard and send a first message, see the [README](../README.md). To let another agent direct Switchboard, see [MCP server](mcp-server.md). For behavior that differs between Claude Code, Codex, and Antigravity, see [Agent CLI support and limitations](limitations.md).

## Projects and agents

A project is bound to one folder, usually a repository, and everything its agents do happens in that folder. Switchboard keeps the project's own state under `~/Library/Application Support/switchboard/` and writes nothing into the folder, so moving or deleting the folder does not delete your conversations. One folder can hold more than one project, so separate pieces of work can run against the same code.

An agent is one CLI running in the project's folder with its own conversation. Switchboard starts the CLI for you, using the install, sign-in, and configuration you already have. A project can hold any number of agents, including several of the same CLI. Each agent has a private conversation, and all of them work in the same files, so each one reads the others' uncommitted changes.

The project list shows which projects are still running and marks a project when its background work finishes.

## Coordinating agents

A fan-out sends one instruction to several agents, for example asking several reviewers to assess the same plan. A fan-in brings their work back: select one or more responses as sources for a new message, or use a workflow to wait for every reviewer, combine their responses, and pass the result to another agent.

Forwarding uses the agents' actual responses and labels each source for the recipient. If a selected agent is still working, Switchboard holds the dependent message until the response is ready. You can add your own instructions or a prompt while forwarding, so the handoff says what the next agent should do with the material.

Fork creates a new agent from an existing Claude Code or Codex conversation. With one such agent selected, the Fork half of the send button sends your message to `<name>-fork`, which inherits the conversation so far while the original stays untouched. A Codex agent's card also has Fork in its "…" menu, which creates the fork without sending anything.

Model and reasoning effort are independent quick-choice sets per agent, switched from the sidebar card. Per-agent-type defaults in Settings prefill Add Agent and new projects.

A Claude Code or Codex agent also has a **compaction limit**: when its conversation nears that size, its CLI replaces the older messages with a summary. Set the limit when you add the agent, and change it from the menu on the agent's card, beside its model and effort. The change applies to messages you send after it; queued messages keep their limit. A model that takes only Auto, such as Sonnet 4.6, shows it on the card without a menu. The context gauge on the agent's card divides the conversation's size by the limit, so it shows how close the agent is to compacting. For a Codex agent it divides by the limit the last turn ran with, so a change shows after the next turn. The gauge isn't shown while the conversation is larger than the limit, such as after a switch to a model with a smaller one; **Compact context** and **Context breakdown** are still in the ⋯ menu. [Agent CLI support and limitations](limitations.md) lists where the limit is inexact.

Panes make the routing visible: keep agents with related roles together and address the pane as a group, while every agent stays an independent session you can also target directly.

## Prompts and workflows

Prompts are reusable, optionally parameterized text templates from Switchboard's built-in library, local files, or an HTTP MCP prompt server. The compose bar presents a prompt's arguments as fields, previews the rendered result, and renders the same template for every supported CLI, so your prompt library is configured once.

Add an HTTP MCP prompt server under Settings → Prompts → **Add prompt server**, with one of two authentication modes. **OAuth sign-in** opens your browser to sign in with the server's own accounts; the server must support OAuth dynamic client registration. [Tiddly](https://tiddly.me) works this way: add `https://prompts-mcp.tiddly.me/mcp`, then click Sign in on its row. **Bearer token** is for servers without OAuth and for headless use: paste a token minted by the server (for Tiddly, a Personal Access Token). Tokens are stored in your OS keychain. Stdio MCP servers are not yet supported.

Workflows record routing you otherwise repeat by hand: send a prompt to several agents, wait for them, aggregate their responses, and hand the result to the next agent. Switchboard includes built-in workflows, and you can write personal YAML workflows available in every project on this Mac. The invocation form shows what a workflow will do and lets you bind its agent roles; while it runs, the compose area shows the current step.

To write your own workflow, open Settings → Workflows, which shows the folder that holds your workflow files. Copy a built-in there with **Copy to my workflows** and edit it, or ask an agent to write one: [Authoring a workflow](agent-instructions/workflows.md) is a guide written for an agent to read, and [the workflow spec](workflow-spec.md) defines the file format.

## Transcripts, search, and pins

Switchboard merges a project's agent sessions into one chronological transcript with agent attribution, tool calls, reasoning, failures, cancellations, and context-compaction boundaries. Compact mode keeps routine detail out of the way without removing it.

Press ⌘F to search message text across the project, filter by role or pinned status, and preview a result before jumping to it. Messages from hidden or unassigned agents are searchable but can't be jumped to until the agent is visible in a pane.

A pinned message appears in full in the sidebar, where it stays visible while you work elsewhere in the transcript, and jumping from it scrolls to the original. Pins can also be added or filtered from search.

## Transcript panes

By default a project shows one unified transcript. You can split it into side-by-side panes, for example reviewers on the left and the implementer on the right, where each pane shows only its agents' conversation.

- **Create and populate a pane**: click **+** in the project header to add an empty pane, then use an agent's **⋯ menu** to move it there. **Move to new pane** does both at once.
- **Send to a pane**: click a pane's header (or ⌘-click inside it, type `@panename` in the composer, or press ⌘⌥1 through ⌘⌥9) to make its agents the recipients. The targeted pane shows a green ring.
- **Rename, resize, close**: rename from the pencil icon in the header and resize by dragging the divider. Closing a pane leaves its agents unassigned but still working. **Return to unified view** from a pane's menu shows every agent together again.
- **Hide agents**: the eye icon on an agent's card hides its messages without removing it (⌥-click to solo it). Hidden agents still receive messages you send them, and the recipient chip warns when you're about to message one.

The layout is remembered per project on this machine.

## Git view

![Git view](images/git-view.png)

The **Git view** shows branch changes against a comparison base, uncommitted changes, individual commits, and file diffs without leaving the app. It is read-only: Switchboard does not stage, commit, or replace a Git client.

## Notifications

Switchboard posts one macOS notification when a project goes quiet: every message to its agents has finished and no workflow is running. It names the project and the agents and workflows involved, says if any failed, and leaves out work you cancelled. Clicking it brings Switchboard forward.

When Switchboard isn't the app you're using, everything notifies. When it is, the project on screen stays quiet, and so do your other projects by default; the project list marks them as finished instead. Turn on the second setting in Settings → Notifications to be notified about other projects while you're in Switchboard, and turn off the first to silence everything.

The first time it needs to notify you, macOS asks for permission. **The Allow button is behind the "Options" dropdown**, and the prompt is easy to dismiss without noticing it:

<!-- Sized in HTML, not scaled down on disk: the capture is 2x, so rendering it at
     half its pixel width keeps it crisp on a Retina display. -->
<img src="images/notification-permission.png" width="368" alt="macOS notification permission prompt, with Allow under the Options dropdown" />

If you miss it, Settings → Notifications tells you macOS is blocking notifications and where to turn them back on (System Settings → Notifications → Applications → Switchboard).
