# Switchboard

![Switchboard](docs/images/banner.png)

[![Download for macOS](<https://img.shields.io/badge/Download-macOS%20(Apple%20silicon)-000000?style=for-the-badge&logo=apple>)](https://github.com/shane-kercheval/switchboard/releases/latest/download/Switchboard.dmg)

Switchboard is a macOS app for orchestrating AI coding agents: directing several Claude Code, Codex, and Antigravity agents at once and passing replies between them. It gives you one interface to all three CLIs, with operations that work across them, such as:

- **Fan-out.** Send one message to several agents at once, whichever CLIs they run on. Each agent answers in its own conversation, and the replies appear in one transcript, labeled by agent.
- **Forwarding and fan-in.** Send one agent's reply, or several agents' replies together, to another agent with your own instructions. If a source agent is still working, Switchboard holds the message until that reply is ready.
- **Workflows.** Run a saved sequence of these steps from a YAML file. The built-in `review-and-reconcile` workflow has several agents review a change in parallel, gives their reviews to a worker agent for a verdict, has the reviewers respond to the verdict, and ends with the worker's final recommendation. You can write your own workflows.
- **Prompts.** Send a saved prompt with its arguments filled in. One library serves every CLI: it holds Switchboard's built-in prompts, your local files, and the prompts of any HTTP MCP prompt server you add.

A person and an agent use the same operations:

- **You orchestrate** in Switchboard's window.
- **An agent orchestrates** through Switchboard's MCP server. An agent you already run, such as Claude Code, gets tools to create agents, send and forward messages, wait for replies, and run workflows. Every message it sends appears in the window, where you can read it and stop it.

![You use Switchboard through its desktop UI and an agent uses it through its MCP server; its fan-out, forwarding, workflows, and prompts reach Claude Code, Codex, and Antigravity through one interface.](docs/images/architecture.svg)

For example, you ask Claude Code for a change. Through Switchboard, it starts one agent to write the change and two agents on other models to review it, forwards both reviews to the first agent, and reports the result to you.

The agents are the CLIs you already have installed and signed in to, so they run with your own subscriptions, settings, and MCP servers.

![Project view](docs/images/project-view.png)

This project has three agents, one on each CLI. The transcript is split into two panes: the agent that writes the code is on the left, and two reviewers, one Codex and one Antigravity, are on the right, with their replies to the same request side by side. The sidebar shows each agent's model and, when its CLI reports it, its context use, and the usage limits of each CLI.

## More features

- **Forks.** Create a new Claude Code or Codex agent that inherits a conversation so far, to try another approach while the original stays untouched.
- **A model and reasoning effort for each agent.** You can change either one from the agent's card. For a Claude Code or Codex agent, you can also set from the card how large its conversation can grow before the CLI replaces older messages with a summary, and the card shows how close the conversation is to that limit.
- **Panes, search, and pins.** Split the transcript into side-by-side panes, for example the implementer in one and the reviewers in another, search message text across agents, and pin messages so they stay in view.
- **Git view.** See a branch's changes against a comparison base, uncommitted changes, commits, and file diffs. It is read-only: Switchboard does not stage or commit.
- **Notifications.** Switchboard posts a macOS notification when a project's agents finish and when a workflow run ends.

## Requirements

- **A Mac with Apple silicon.** Switchboard has been tested on macOS 27.0.1. There is no download for Intel Macs, and building from source on an Intel Mac is untested.
- **At least one of these CLIs, installed and signed in from your terminal:** [Claude Code](https://code.claude.com/docs/en/quickstart), [Codex](https://developers.openai.com/codex/cli), or [Antigravity](https://antigravity.google/docs/cli-install). Switchboard's welcome screen shows which of them it found.

> [!WARNING]
> **Agents run without approval prompts.** Switchboard starts each CLI with its approval prompts off: Claude Code and Antigravity with `--dangerously-skip-permissions`, and Codex with `--dangerously-bypass-approvals-and-sandbox`, which also turns off Codex's sandbox. An agent can therefore run any command, and read and change any file the operating system lets Switchboard reach, without asking you first. [Agent CLI support and limitations](docs/limitations.md) has the details.

## Install

[Download Switchboard](https://github.com/shane-kercheval/switchboard/releases/latest/download/Switchboard.dmg), open the DMG, and drag Switchboard to Applications. The first time you open it, macOS asks once to confirm that you want to open an app downloaded from the internet.

Switchboard updates itself. Shortly after it starts and then every hour, it requests a small update file from GitHub, and it sends nothing about your projects. When that file names a new version, Switchboard downloads it in the background and shows an Update button next to the settings icon. Clicking the button installs the update and restarts Switchboard. Switchboard installs an update only when no agent or workflow is running.

To build Switchboard from source instead, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Quick start

### In the window

These steps send one question to two agents, then forward one agent's answer to the other.

1. Open Switchboard and click **Add project**. Choose the folder the agents will work in, usually a repository, and name the project. Switchboard creates one agent for each CLI it found and lists them in the Agents sidebar. It writes nothing into the folder.
2. If the project has only one agent, click **+** at the top of the Agents sidebar and add a second one. Two agents of the same CLI work too.
3. Type a question in the compose bar. In the **To** row, click an agent's chip to add or remove that agent as a recipient, and select both agents. Press ⌘+Enter to send. Each agent answers in the transcript under its own name.
4. To forward the first agent's answer, click **Forward an agent's output**, the arrow at the right of the compose bar, and pick the first agent. Select only the second agent in the **To** row, type what it should do with the answer, such as "Do you agree with this answer?", and send. The second agent receives your message together with the first agent's latest reply, labeled with that agent's name.
5. To run a workflow, click **Run a workflow** at the right of the compose bar, choose one, and assign your agents to its roles.

[Using Switchboard](docs/user-guide.md) covers the rest of the window.

### Through an agent

> [!WARNING]
> **The MCP server is off by default. Agents run without approval prompts, so once the server is on, any program that holds its token can run commands on your Mac.** Read [MCP server](docs/mcp-server.md) before you turn it on.

These steps connect Claude Code. [MCP server](docs/mcp-server.md) has the setup for Codex and Claude Desktop.

1. In Switchboard, open Settings → MCP Server and turn the server on.
2. Copy the `claude mcp add` command that the page shows, which has the token filled in, and run it once in a terminal, in any folder.
3. Start a new Claude Code session and ask it to use Switchboard. For example: "In Switchboard, create a project for ~/repos/my-app with one Claude Code agent and one Codex agent. Ask both how the tests are organized, then have the Codex agent check the Claude Code agent's answer."
4. Watch the project in Switchboard's window. Each message Claude Code sends appears there like your own, and you can stop it there.
5. To have Claude Code direct the agents and write no code itself, copy one of the orchestrator prompts from Settings → MCP Server and give it to Claude Code at the start of a session.

## How it works

- **Switchboard starts the CLIs you installed.** Each agent is a process of its own CLI, started in the project's folder. Switchboard does not replace or modify the CLIs.
- **Your project folder holds nothing of Switchboard's.** Each CLI stores its agents' replies in its own session files, and Switchboard reads them from there. Switchboard stores your messages and its own settings under `~/Library/Application Support/switchboard/`.
- **Switchboard runs only on your Mac.** It has no account and no hosted service. Each CLI talks to its own provider as it does in a terminal.
- **Switchboard has no planner of its own.** A message is sent only when you, a workflow you started, or an agent you connected over MCP sends it.

## Documentation

- [Using Switchboard](docs/user-guide.md): forwarding, forks, prompts, workflows, panes, search, pins, the Git view, and notifications.
- [MCP server](docs/mcp-server.md): setup for Claude Code, Codex, and Claude Desktop, and what a connected agent can do.
- [Agent CLI support and limitations](docs/limitations.md): what differs between Claude Code, Codex, and Antigravity, and what to do when an agent fails.
- [Authoring a workflow](docs/agent-instructions/workflows.md): a guide you can give to an agent that writes a workflow for you. [The workflow spec](docs/workflow-spec.md) defines the file format.
- [System design](docs/system-design.md): what Switchboard is and the reasons for its design.

## Contributing

Bug reports and feedback are welcome as [issues](https://github.com/shane-kercheval/switchboard/issues). To build from source or change the code, see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Apache 2.0. See [LICENSE](./LICENSE).
