# Switchboard

![Switchboard](docs/images/banner.png)

[![Download for macOS](<https://img.shields.io/badge/Download-macOS%20(Apple%20silicon)-000000?style=for-the-badge&logo=apple>)](https://github.com/shane-kercheval/switchboard/releases/latest/download/Switchboard.dmg)

Switchboard is a macOS app that gives Claude Code, Codex, and Antigravity one common interface for running several sessions at once. You use it from the desktop UI, or another agent, such as Claude Code, uses it through Switchboard's MCP server.

**An agent orchestrates.** Switchboard's MCP server gives an agent, such as Claude Code, tools to create other agents, send them messages, and read their replies. For example, Claude Code can ask Codex and Antigravity to review a change it just made, and each review comes back to Claude Code as a tool result. Every message appears in Switchboard's window, where you can monitor progress and individual sub-agent responses.

**You orchestrate.** The desktop UI allows users to interact with Claude Code, Codex, and Antigravity agents directly. You can send one message to several agents at once, forward one agent's reply to another, and run saved multi-step workflows. For example, you can ask Claude Code and Codex the same question, and both answers appear in one transcript, labeled by agent.

The agents are the CLIs you already have installed and signed in to, so they run with your own subscriptions, settings, and MCP servers.

![You use Switchboard through its desktop UI and an agent uses it through its MCP server; its fan-out, forwarding, workflows, and prompts reach Claude Code, Codex, and Antigravity through one interface.](docs/images/architecture.svg)

![Project view](docs/images/project-view.png)

**Projects** are where the work happens. A project holds any number of agents (here one implementing while two review its work), and you can split the transcript into side-by-side panes to keep each group's conversation readable. The compose bar sends to whichever agents or panes you target, so fanning a message out to every reviewer is one send.

![Git view](docs/images/git-view.png)

The **Git view** shows branch changes against a comparison base, uncommitted changes, individual commits, and file diffs without leaving the app. It is read-only: Switchboard does not stage, commit, or replace a Git client.

## Features

- **Work with multiple CLI agents in one project.** Any mix of Claude Code, Codex, and Antigravity sessions, each with its own conversation and status.
- **Fan-out and fan-in.** Send one request to several agents, then forward one or more responses into the next message, or let a workflow wait for them, combine them, and send the result onward.
- **Fork a conversation.** Create a new Claude Code or Codex agent that inherits the conversation so far, to try another approach while the original stays untouched.
- **Group agents into transcript panes.** Keep implementers and reviewers together, target a pane as one recipient, and hide or solo agents for a quieter view.
- **One prompt library across your agent CLIs.** Parameterized prompts from the built-in library, local files, or HTTP MCP prompt servers, rendered for whichever agents you select.
- **Reusable multi-agent workflows.** Built-in and user-authored workflows route prompts, run agents in parallel, wait for their responses, combine the results, and pass them on.
- **Pins.** Keep complete messages beside the transcript and jump back to where they came from.
- **Search.** Search message text across agents, filter by role or pinned status, and jump to a result.
- **Work across projects.** The project list shows which projects are still running and marks background work when it finishes.
- **macOS notifications** when a project's agents finish and when a workflow run ends.
- **Independent model and reasoning-effort choices** per agent, switchable from the sidebar.
- **Let another agent drive Switchboard.** With the MCP server on, Claude Code, Codex, or Claude Desktop can create agents, send and forward messages, wait for replies, and run workflows over MCP, with every message showing in the window like yours.

## Install

[Download Switchboard](https://github.com/shane-kercheval/switchboard/releases/latest/download/Switchboard.dmg), open the DMG, and drag Switchboard to Applications. The first time you open it, macOS asks once to confirm that you want to open an app downloaded from the internet.

The download runs on Macs with Apple silicon and has been tested on macOS 27.0.1. There is no download for Intel Macs, and building from source on an Intel Mac is untested.

Switchboard updates itself. Shortly after it starts and then every hour, it requests a small update file from GitHub, and it sends nothing about your projects. When that file names a new version, Switchboard downloads it in the background and shows an Update button next to the settings icon. Clicking the button installs the update and restarts Switchboard. Switchboard installs an update only when no agent or workflow is running.

To let Claude Code, Codex, or Claude Desktop use Switchboard, turn on the MCP server in Settings → MCP Server, which shows the setup for each with the token filled in. Read [MCP server](#mcp-server) first: a connected agent can run commands on your Mac without approval prompts.

### Build from source (contributors)

A copy built from source does not check for updates.

**1. Clone the repo:**

```sh
git clone https://github.com/shane-kercheval/switchboard
cd switchboard
```

**2. Install the prerequisites** (one-time):

- **Xcode Command Line Tools**: `xcode-select --install`
- **Rust**: install [rustup](https://rustup.rs); the pinned toolchain installs itself on the first build. Restart your terminal afterwards (or run `source "$HOME/.cargo/env"`) so `cargo` is on your `PATH`.
- **Node** 22 or newer. CI runs the version pinned in [`.nvmrc`](./.nvmrc); any 22+ builds the app.
- **pnpm**, the version pinned by `packageManager` in [`package.json`](./package.json): `brew install pnpm` or `npm install -g pnpm@<that version>`.

Confirm the toolchain resolves before continuing:

```sh
node --version   # 22 or newer
pnpm --version   # should match `packageManager` in package.json
```

**3. Build, install, and launch:**

```sh
make install   # install JS dependencies (pnpm install --frozen-lockfile)
make deploy    # build, install to /Applications, and launch
```

Update with `git pull && make deploy`; remove with `make uninstall-app`.

## Why

Running several AI coding agents in parallel (one to plan, others to review, one to implement) gives better results than one agent, but the coordination is busywork: copy-paste between terminals, tracking which agent has which context, applying prompt templates by hand.

Switchboard automates that routing and keeps you in the decisions that matter: is this plan good enough to implement? Which review feedback is worth acting on? You make the calls; Switchboard moves the messages.

## Coordinating agents

A fan-out sends one instruction to several agents, for example asking several reviewers to assess the same plan. A fan-in brings their work back: select one or more responses as sources for a new message, or use a workflow to wait for every reviewer, combine their responses, and pass the result to another agent.

Forwarding uses the agents' actual responses and labels each source for the recipient. If a selected agent is still working, Switchboard holds the dependent message until the response is ready. You can add your own instructions or a prompt while forwarding, so the handoff says what the next agent should do with the material.

Fork creates a new agent from an existing Claude Code or Codex conversation. With one such agent selected, the Fork half of the send button sends your message to `<name>-fork`, which inherits the conversation so far while the original stays untouched. A Codex agent's card also has Fork in its "…" menu, which creates the fork without sending anything.

Model and reasoning effort are independent quick-choice sets per agent, switched from the sidebar card. Per-agent-type defaults in Settings prefill Add Agent and new projects.

Panes make the routing visible: keep agents with related roles together and address the pane as a group, while every agent stays an independent session you can also target directly.

## Prompts and workflows

Prompts are reusable, optionally parameterized text templates from Switchboard's built-in library, local files, or an HTTP MCP prompt server. The compose bar presents a prompt's arguments as fields, previews the rendered result, and renders the same template for every supported CLI, so your prompt library is configured once.

Add an HTTP MCP prompt server under Settings → Prompts → **Add prompt server**, with one of two authentication modes. **OAuth sign-in** opens your browser to sign in with the server's own accounts; the server must support OAuth dynamic client registration. [Tiddly](https://tiddly.me) works this way: add `https://prompts-mcp.tiddly.me/mcp`, then click Sign in on its row. **Bearer token** is for servers without OAuth and for headless use: paste a token minted by the server (for Tiddly, a Personal Access Token). Tokens are stored in your OS keychain. Stdio MCP servers are not yet supported.

Switchboard keeps all MCP prompt-provider credentials in one Keychain item. Upgrading from the older per-provider format means signing in to OAuth providers again and re-adding bearer providers; the old per-provider Keychain entries can then be deleted. A rebuilt ad-hoc app asks for Keychain access once after you choose **Always Allow**.

Workflows record routing you otherwise repeat by hand: send a prompt to several agents, wait for them, aggregate their responses, and hand the result to the next agent. Switchboard includes built-in workflows, and you can write personal YAML workflows available in every project on this Mac. The invocation form shows what a workflow will do and lets you bind its agent roles; while it runs, the compose area shows the current step.

## Transcripts, search, and pins

Switchboard merges a project's agent sessions into one chronological transcript with agent attribution, tool calls, reasoning, failures, cancellations, and context-compaction boundaries. Compact mode keeps routine detail out of the way without removing it.

Press ⌘F to search message text across the project, filter by role or pinned status, and preview a result before jumping to it. Messages from hidden or unassigned agents are searchable but can't be jumped to until the agent is visible in a pane.

A pinned message appears in full in the sidebar, where it stays visible while you work elsewhere in the transcript, and jumping from it scrolls to the original. Pins can also be added or filtered from search.

## Transcript panes

By default a project shows one unified transcript. You can split it into side-by-side panes, for example reviewers on the left and the implementer on the right, where each pane shows only its agents' conversation.

- **Create and populate a pane**: click **+** in the project header to add an empty pane, then use an agent's **⋯ menu** to move it there. **Move to new pane** does both at once.
- **Send to a pane**: click a pane's header (or ⌘-click inside it, type `@panename` in the composer, or press ⌘⌥1–9) to make its agents the recipients. The targeted pane shows a green ring.
- **Rename, resize, close**: rename from the pencil icon in the header and resize by dragging the divider. Closing a pane leaves its agents unassigned but still working. **Return to unified view** from a pane's menu shows every agent together again.
- **Hide agents**: the eye icon on an agent's card hides its messages without removing it (⌥-click to solo it). Hidden agents still receive messages you send them, and the recipient chip warns when you're about to message one.

The layout is remembered per project on this machine.

## Non-goals

- Replacing the agent CLIs. Switchboard drives them; it doesn't reimplement them.
- Prescribing a software development lifecycle. Workflows are user-defined; Switchboard ships defaults but doesn't impose process.
- Managing git, CI, or PR workflows. Out of scope.
- Cross-session persistent agent memory. Possibly a future addition; not in scope for v1.
- A hosted / SaaS service. Switchboard runs locally on your machine. A future hosted service may exist for cross-machine sync of workflows and prompts; that is not v1.

## Upgrading from a pre-store version

Switchboard used to keep each project's state in a `.switchboard/` folder inside the working directory. It now keeps everything under `~/Library/Application Support/switchboard/`, so moving or deleting a checkout no longer takes its history with it.

Projects from before that change don't appear until you migrate them; the old folders are untouched until you do. Run this from a checkout **before** using the new version, because the first time the new version saves its settings it drops the directory list the tool reads:

```
cargo run -p switchboard-migrate
```

It copies each directory's projects into the new location and prints a report. It never modifies or deletes the originals, so if the result looks wrong, delete the new store and run it again. Unavailable directories (a deleted worktree, an unplugged disk) are reported and skipped.

## Agent CLI support and limitations

Switchboard drives each agent through its own CLI, so it inherits that CLI's capabilities and a few limitations worth knowing:

- **Agents run with approval prompts off.** Every agent CLI is launched in its maximum-autonomy mode (Codex with its sandbox off too), so an agent can read and change any file the operating system lets Switchboard reach. Claude's `permissions.blockReadsOutsideWorkingDirectories` setting doesn't apply inside Switchboard, and `permissions.blockWritesOutsideWorkingDirectories` doesn't stop writes outside the project; a Bash sandbox configured in Claude's settings may still apply.
- **A very large paste becomes a file attachment, and a message over 768 KB is refused.** Pasting more than about 50,000 characters saves the text as `pasted-1.txt` and attaches it (a notice offers _Paste as text instead_). Messages reach each CLI as a command-line argument, which macOS caps at 1 MB, so a message over 768 KB including forwarded replies is refused; attach it as a file.
- **Model and effort quick choices** are per agent type, set in Settings; Add Agent and new projects use them. The transcript records the model each turn ran on.
- **Reasoning effort depends on the model.** When you assign an active effort, the picker disables unsupported levels, such as `ultra` on GPT-6 Luna. For known Claude Code, Codex, and Antigravity models, MCP refuses unsupported explicit efforts and lists the accepted levels or says the model takes no effort. When creating an agent or changing only its model, MCP adjusts or clears an unsupported inherited or kept effort and returns what it saved.
- **Antigravity agents can choose Gemini 4 Neon, Gemini 4 Carbon or Gemini 4 Hydrogen.** Antigravity's Claude models work better as Claude Code agents, and an agent already on another Antigravity model keeps it while Antigravity still offers it.
- **Antigravity's Environment card lists skills from standard folders.** It shows folder names and qualified user plugin skills, not the full list `agy` loads. It does not apply `.agents/skills.json` additions or exclusions, search parent folders up to the Git root, or list built-ins or workspace plugins. The scan checks that `SKILL.md` exists but does not validate its header or use a different name from it. It can also list workspace skills whose symlinks point outside the repository, which `agy` excludes.
- **An Antigravity agent with an effort level fails with "--effort is not supported for model" when Google has retired its model, the model takes no effort level, or the model name is not one Antigravity knows, such as a display name ("Gemini 4 Neon" rather than `gemini-4-neon`) set over MCP. One on a retired model with no effort level fails with "not recognized as a known model".** Google changes Antigravity's models without an update. Pick another model for the agent, and in Settings if it was your default.
- **Claude Code and Codex don't show their reasoning; Antigravity does.** Anthropic strips it from what Claude Code receives and Codex encrypts it, so for those two the transcript shows the answer and tool calls only.
- **Reopening a stopped Antigravity reply.** When you reopen a project after stopping an Antigravity turn, the Cancelled marker remains. If Antigravity saved part of its reply, you can read it and expand any saved thinking, but it shows no model or effort label.
- **Codex models depend on your plan and CLI version.** With a ChatGPT subscription only your plan's models are available. OpenAI's model catalog lists Codex 0.177.0 or newer for GPT-6.3 Astra and 0.166.0 or newer for GPT-6.2 Sol, and OpenAI lists 0.159.0 for GPT-6.1 Terra. An older Codex can refuse a model with an error that reads like a plan limit. Update Codex first; on Enterprise and Edu plans an administrator may also need to turn the model on.
- **Antigravity's Usage limits meters need `agy` 1.5.22 or newer and a signed-in account.** The panel hides pools you have never used.
- **The Codex usage meter needs a current Codex CLI.** Older versions report one limit without saying which, so the usage card stays empty until you update.
- **"⚡ using credits" under a full Claude or Codex bar means the plan's allowance is spent and the harness is billing paid credits.** Turns keep completing; the bar stays in the warning color so you notice before the bill does. For Codex the line needs credits on your plan (a plan without credits refuses instead) and disappears when the window resets. Codex reports no per-turn cost.
- **When your Codex weekly allowance runs out, every model refuses in Switchboard, but `codex` in a terminal offers a reserve model and keeps working.** Switchboard doesn't offer that model. After the reset, the meter updates when a Codex agent next finishes a turn or when you reopen the sidebar; the card shows when it last read.
- **Codex's context gauge reads 258K on GPT-6.3 Astra and 475K on GPT-6.2 Sol, though OpenAI's model pages list a 1,050,000-token window.** The gauge shows Codex's default window, and Switchboard keeps Codex's defaults and sets no window itself. To raise it, set `model_context_window` in `~/.codex/config.toml`, up to 872,000, and the gauge follows. A larger window can use more of your plan's usage.
- **Switchboard marks a folder trusted in Codex on its first Codex turn there, so the folder's `.codex/config.toml` settings and MCP servers load.** The mark is a permanent entry in `~/.codex/config.toml`. If you marked the folder untrusted in Codex, or `~/.codex/config.toml` can't be written, Switchboard leaves the folder unmarked, and its settings load only if Codex already trusts it. Switchboard checks the Codex version once for each folder, so restart it after you change which Codex version runs.
- **Gemini is no longer supported.** Google withdrew Gemini CLI access for individual accounts. Use Antigravity, Google's replacement, instead.
- **An Antigravity agent can fail at once with "INVALID_ARGUMENT (code 400) … enum … cannot be empty".** It happens when the agent starts alongside other Antigravity sessions and an MCP server in your Antigravity config lists `null` among a tool argument's allowed values. Send again; if it keeps happening, remove that server from Antigravity's MCP configuration.
- **Some messages can't be pinned.** Pin is disabled for messages with no identity that survives reopening: some imported history and every Antigravity reply. Messages you send through Switchboard can be pinned.
- **Claude Code can leave work running in the background, and the reply waits for it.** The agent shows as working until that work ends, then Claude reports the result in the same reply. Work that never ends on its own (a dev server) is stopped after 10 minutes by default, unless Claude set a longer limit for it (at most 2 hours by default); Stop ends it sooner. Needs Claude Code 2.1.292 or newer.
- **Antigravity waits for a command it has moved to the background, which it does to a command that runs past a wait of at most 10 seconds.** The agent shows as working until the command ends or you press Stop, for up to 24 hours, and Antigravity can then add a follow-up to the same reply.
- **Terminal-continued sessions.** Continue a session in the CLI's own terminal and Claude Code picks up the new turns when you return to the project; Codex and Antigravity need Switchboard reopened.
- **One conversation, one running turn, across everything Switchboard runs.** A development build and the installed app see the same CLI conversations, and while Fork is creating a branch the original can't start a turn (for Claude until the fork's first turn finishes, for Codex about a second). The second send is refused with "this conversation is already in use by a running turn"; resend when it finishes. A conversation you also drive from a terminal is outside what Switchboard can see.
- **Browser access is Claude Code only, and off until you turn it on.** With the [Claude in Chrome](https://chromewebstore.google.com/detail/claude/fcoeoabgfenejglbffodgkkbkcdhcgfn) extension installed, Settings → Agents → Browser access lets Claude agents use a visible Chrome window with your logins. It needs a Claude Pro, Max, Team, or Enterprise plan. If the extension is missing, agents report the browser unavailable when they try it. With more than one browser connected, the first agent that needs it asks which to use, once. Codex's browser support is separate, switched on in the ChatGPT desktop app.
- **Antigravity agents get Switchboard's own MCP server if you register it in Antigravity's configuration.** Switchboard turns that server off for its Claude Code and Codex agents, but Antigravity has no way to turn a server off for one run, so leave it out of Antigravity's configuration. Codex agents also get it when only a project's `.codex/config.toml` registers it, so leave it out of project files too.
- **Fork works for Claude Code and Codex agents, one at a time.** The Fork half of the send button appears when exactly one idle Claude Code or Codex agent with a session is selected and the project's history has loaded. A Codex card's menu also offers Fork without a message; Claude Code can't branch without one. Antigravity can't branch at all, and multi-agent sends can't fork.
- **A Codex fork depends on its original's session file.** The fork points into the original's Codex file rather than copying it, so deleting that file stops the fork until the file is back. Deleting the original agent in Switchboard is safe; Switchboard never deletes Codex's session files.
- **Codex compactions are only partly shown.** Codex compacts on its own mid-reply, which Switchboard doesn't mark. A compaction run as its own step (_Compact context_ in Switchboard or `/compact` in Codex's terminal) shows as "Context compacted", without a summary to open, because Codex encrypts it.
- **Compacting works for Claude Code and Codex agents, not Antigravity.** _Compact context_ asks the harness to summarize the conversation and carry on from the summary. It queues like a message, and Stop cancels it. Antigravity's CLI has its own `/compact` command, but Switchboard has no action built on it. A `/compact` typed as a message reaches Antigravity as ordinary text, and the model can claim to have compacted without doing so. Claude shows before/after token counts for the current session; Codex shows none, but the context gauge drops. After a restart a "Context compacted" marker remains. The compact button at the top of the agents sidebar compacts every agent at once: one click arms it and says how many, a second click compacts them as queued turns, skipping agents just compacted or never sent anything.
- **Seeing what's in a context window is Claude Code only.** The chart icon on a Claude agent's context gauge opens _Context breakdown_: the window split by system prompt, tools, each MCP server's tools, custom agents, memory files, and skills. It takes about a second and queues like a message. The panel shows when it was taken; press Refresh for a current reading. Codex invents a breakdown for `/context`, and Antigravity has no headless version, so neither is offered.

## Notifications

Switchboard posts one macOS notification when a project goes quiet: every message to its agents has finished and no workflow is running. It names the project and the agents and workflows involved, says if any failed, and leaves out work you cancelled. Clicking it brings Switchboard forward.

When Switchboard isn't the app you're using, everything notifies. When it is, the project on screen stays quiet, and so do your other projects by default; the project list marks them as finished instead. Turn on the second setting in Settings → Notifications to be notified about other projects while you're in Switchboard, and turn off the first to silence everything.

The first time it needs to notify you, macOS asks for permission. **The Allow button is behind the "Options" dropdown**, and the prompt is easy to dismiss without noticing it:

<!-- Sized in HTML, not scaled down on disk: the capture is 2x, so rendering it at
     half its pixel width keeps it crisp on a Retina display. -->
<img src="docs/images/notification-permission.png" width="368" alt="macOS notification permission prompt, with Allow under the Options dropdown" />

If you miss it, Settings → Notifications tells you macOS is blocking notifications and where to turn them back on (System Settings → Notifications → Applications → Switchboard).

## MCP server

**An agent connected over MCP has the same reach as the keyboard. Agents run without approval prompts, so any program holding the token can run commands on your Mac. It is off by default; regenerate the token in Settings → MCP Server to revoke every client.**

Switchboard's MCP server lets an agent you run elsewhere (Claude Code, Codex, or Claude Desktop) work your projects as you do: create projects and agents, archive and unarchive projects, send messages (files attached, such as a screenshot or a log) and wait for replies, forward answers, run workflows, read conversations, compact and fork agents, and read the usage and context figures the window shows. Every message it sends appears in the window like your own, queued or running, and you can cancel it there.

Turn it on in **Settings → MCP Server**. Switchboard then listens on `127.0.0.1` only (port 47821 by default) and creates a token. Settings shows ready-to-paste setup for each client, with the token filled in:

- **Claude Code**: a `claude mcp add --scope user` command. Run it once, in any folder. It registers Switchboard for every folder, in a terminal and in the Claude desktop app's Code tab, and saves the token in your private `~/.claude.json`. Don't use `--scope project`, which writes the token into a committed file.
- **Codex**: a `[mcp_servers.switchboard]` block for `~/.codex/config.toml`, plus an `export SWITCHBOARD_TOKEN=…` line. Keep that line in a file only you can read (for example `~/.switchboard-token` with `chmod 600`) and source it from your shell profile, since `~/.zshrc` itself can be read by other accounts. Add `tool_timeout_sec = 900` to the block, because Codex otherwise ends tool calls after 300 seconds.
- **Claude Desktop**: an entry named `switchboard-chat` for `claude_desktop_config.json` (Settings → Developer → Edit Config) that runs [`mcp-remote`](https://github.com/geelen/mcp-remote) through `npx`. Replace the two placeholder paths with the output of `which npx` and its folder, because Claude Desktop doesn't read your shell profile. This entry is for the Chat tab: through it, Switchboard keeps replies and conversations under 45,000 characters, and each wait stops at 50 seconds. Under this name, a Code tab session that also has the Claude Code entry lists both sets of tools, and long waits go through the `switchboard` ones. If you set this up before and still have an `mcp-remote` entry named `switchboard`, rename it or remove it, because the Code tab otherwise calls through it and each wait stops at 50 seconds.

**The agents Switchboard starts don't get these tools.** They run with your Claude Code and Codex configuration, so for each Claude Code and Codex agent it starts, Switchboard turns off any MCP server named `switchboard` or at this instance's address (`127.0.0.1` or `localhost` at its port). Keep the name `switchboard`. For Claude Code, Switchboard also turns off a server named `switchboard-chat`, the Claude Desktop entry, which `claude mcp add-from-claude-desktop` would copy in under that name; an `mcp-remote` bridge registered under any other name stays on. For Codex, Switchboard reads only `~/.codex/config.toml` and `/etc/codex/config.toml`, so an entry in a project's `.codex/config.toml` stays on, and so does an entry it can't safely turn off, such as one in a file it can't parse; Switchboard logs a warning rather than stop the agent. An agent's card lists the MCP servers in its configuration, so it can still show `switchboard` there. Antigravity has no way to do this; see [Agent CLI support and limitations](#agent-cli-support-and-limitations). This guards against mistakes, not against an agent: an agent runs without approval prompts and could read the token and reach the port itself. It also means an agent inside Switchboard can't direct Switchboard. Run your orchestrator outside it.

What else to know:

- **Stop stops an orchestrator's messages too**, from the compose bar, the project list, or an agent's "Stop agent", and the orchestrator is told. While a workflow runs, the project list's button stops the workflow instead.
- **An orchestrator's messages notify like yours**, so an orchestrator that sends and waits step by step notifies after each step while you're in another app. A workflow run notifies once, at its end.
- **An orchestrator can remove agents, which deletes them and their conversations from Switchboard.** It can't remove one that's working or while a workflow runs in the project. Each fork it creates that finds no empty pane adds a pane.
- **An orchestrator can archive an idle project.** Archived projects remain readable by ID. Starting work returns `project_archived`. Call `unarchive_project` with the project ID, then retry the request. Archive refuses while the project has queued or running work.
- **Turning the MCP server off disconnects every client but doesn't stop their work.** Use Stop for that.
- **Regenerating the token or changing the port disconnects every client**, and each needs the new setup from Settings: for Claude Code, `claude mcp remove switchboard --scope user`, then the new command (if you added Switchboard in one folder before, also run `claude mcp remove switchboard --scope local` in that folder, because that entry takes precedence there); for Codex, update the token file and open a new shell; for Claude Desktop, update the config entry and restart it.
- **Settings → MCP Server also holds two orchestrator prompts**: a role for the connected agent (decide and direct, never code), questioning either as an engineering manager would (engineering, product, UX, security, data) or as a data scientist would (the data, the method, the evidence, the decision a result supports). Give one to your orchestration agent.
- **Several orchestrators can work at once**, and no project has to be open in the window. An agent takes one message at a time (a second gets "agent busy" unless it asks to queue), and a project runs one workflow at a time.
- **Long waits.** A wait runs up to an hour per call from Claude Code, up to Codex's `tool_timeout_sec` (300 seconds unless you raise it), and up to 50 seconds from Claude Desktop's Chat tab. In a terminal, Claude Code moves a long wait to the background. In the Claude desktop app's Code tab the session waits, and a message you type reaches the orchestrator when the wait returns. The agents' work never depends on anyone waiting.
- **On a Mac shared with other user accounts**, the token protects you only while Switchboard is running with the MCP server on; otherwise another account could listen on the port and collect the token from the next client that starts.
- While the MCP server is on, Switchboard asks macOS not to put it into App Nap, so orchestrators get prompt answers with the window closed. The Mac can still sleep.

## Design and discussion

The architectural decisions, functional requirements, and open questions are being worked through in [`docs/`](./docs), starting with [`docs/system-design.md`](./docs/system-design.md). Comments and pushback welcome via issues.

## Repository layout and development

| Path                     | What it is                                                                     | Developer guide                                    |
| ------------------------ | ------------------------------------------------------------------------------ | -------------------------------------------------- |
| [`desktop/`](./desktop/) | The macOS app: Svelte frontend and Tauri shell                                 | [`desktop/README.md`](./desktop/README.md)         |
| [`ios/`](./ios/)         | The iPhone app (early scaffolding)                                             | [`ios/README.md`](./ios/README.md)                 |
| [`crates/`](./crates/)   | Shared Rust: agent CLI adapters, dispatcher, persistence, remote-access crypto | [`AGENTS.md`](./AGENTS.md)                         |
| [`docs/`](./docs/)       | Design, implementation plans, research                                         | [`docs/system-design.md`](./docs/system-design.md) |

Every command runs from the repo root through `make`. [`AGENTS.md`](./AGENTS.md) has project orientation and conventions for humans and AI agents alike.

## License

Apache 2.0. See [LICENSE](./LICENSE).
