# Switchboard

## 1. What Switchboard is

Switchboard is an **orchestrator for AI coding agents**, directed by you or by an agent you run elsewhere — a desktop application you run alongside your existing Claude Code, Codex, and Antigravity setup. It lets you spawn multiple agent sessions within a project, route messages between them, and define reusable workflows for common multi-agent operations like second-opinion code review, plan-and-implement, and parallel-solution adjudication.

More precisely, it is a **workflow engine for primitives, not for processes**. It codifies the *shape* of common multi-agent operations (fan-out, fan-in with template wrapping, sequential handoff, pause-for-user-input, iteration) so they can be invoked with one command instead of manually copy-pasted. It does not impose any larger structure on top of those primitives — there is no built-in concept of "plan phase" or "review phase," no SDLC walkthrough, no opinionated process. The user composes workflows ad hoc and saves the ones they reuse.

The human stays in the loop where judgment matters (deciding what to route, when to revise, when to proceed) and is removed from the loop where mechanics waste time (copy-paste, template application, babysitting parallel agents).

The director does not have to be a person at the keyboard. With **agent access** turned on, an agent the user runs elsewhere (Claude Code, Codex, Claude Desktop) connects to an MCP server inside Switchboard and directs the work through the same operations: create projects and agents, send and forward messages, wait for replies, run workflows, read the conversation. It works under the same rules as the user (the same contention, queueing, and journal), and every message it sends shows in the window as if typed there, so the user can still watch and stop it. §7 "Agent-directed use" describes it; the design and its security are in `docs/implementation_plans/2026-10-09-mcp.md`.

This orchestration model has a useful side effect for prompt management. Because Switchboard resolves prompts itself and sends agents plain text, **prompt-provider configuration lives in *one place* (Switchboard) and works the same way across every agent backend**. A user's prompt library — whether in Tiddly, another MCP server, or Switchboard's local store — uses the same lookup and invocation surface across every harness, without configuring the prompt source in any of them. This is especially useful for harnesses whose native MCP prompt support is limited or absent. (The same does **not** hold for MCP tools or per-harness skills, which are invoked by the model mid-turn and must still be configured in the underlying agent; see section 6.)

## 2. Goals and non-goals

### Goals

- **Multi-agent spawn and management.** Multiple Claude Code, Codex, and Antigravity agent instances run in a single project with user-assigned names.
- **Routing primitives.** Explicit fan-out (one source → many agents, where the source is either a human-composed message or another agent's output), fan-in (many agents → one recipient), and sequential handoff, with optional prompt-template wrapping.
- **Reusable, parameterized workflows.** Workflows are files that compose primitives — invoked by name, parameterized at invocation time.
- **Agent-friendly authoring.** Workflow files and other authorable artifacts (local prompts, project setup) are documented in instruction docs under `docs/agent-instructions/` designed for AI coding agents to consume. The intended authoring path is to point an existing Claude Code, Codex, or Antigravity agent at the relevant instruction file and ask it to generate the artifact from a description, rather than learning the DSL by hand.
- **Autonomous workflow execution.** A workflow continues to run after launch so the user can switch focus to other work without babysitting it (within the lifetime of the Switchboard host process; see §7).
- **Configurable prompt providers.** Apply prompt templates from one or more configured prompt providers during routing, with parameterized substitution. Providers include a built-in local file store (prompts authored as files in the user's Switchboard config directory or a personal prompt-library directory) and any MCP server that exposes prompts (for example [Tiddly](https://tiddly.me)). Provider configuration is centralized in Switchboard, so a user's prompt library works identically across Claude Code, Codex, and future agent backends without per-agent MCP setup. Does not extend to MCP *tools* or to model-discovered *skills*, which remain per-agent concerns.
- **Zero-setup onboarding.** Switchboard ships with example prompts and example workflows in the local store so a new user can invoke a useful workflow within minutes of installation, without configuring an MCP server.
- **Full access to the underlying harness.** Switchboard drives Claude Code, Codex, and Antigravity; it doesn't replace them.
- **Shareable, versioned configuration.** Workflows and project configuration are file-based and human-readable (YAML/JSONL), so they diff and review rather than hiding in a database. Local prompts are likewise file-based and git-friendly, but live in user-global directories (e.g. a personal `~/repos/my-prompts/` library) rather than per-project — see §6.

### Non-goals

- **Replacing the Claude Code, Codex, or Antigravity harness.** Compaction, tool rendering, permission policy, plan mode, hooks, and skills all live in the harnesses. Switchboard drives them via their non-interactive modes (`claude -p`, `codex exec`, `agy -p`).
- **Prescribing a software development lifecycle.** Switchboard does not know about "planner" or "reviewer" as roles with semantics. Roles are labels the user assigns; the tool is agnostic.
- **Managing git, CI, or PR workflows.** Out of scope. Workflows can read agent outputs and route them; they don't run `git commit`, open PRs, or integrate with CI.
- **Cross-session persistent agent memory** (vector DBs, RAG over prior sessions). Considered as a future feature; the v1 architecture should not preclude it but does not implement it.
- **Visual / GUI workflow editor.** Authoring is file-based for V1, supported by agent-consumable instruction docs (see goals — "Agent-friendly authoring"). A visual or form-based workflow editor is not planned until later versions.
- **Multi-user collaboration.** Single-developer tool. Sharing workflows and configurations via git is supported as a side effect of file-based config, but there is no real-time collaboration model.
- **Hosted / SaaS service.** Switchboard runs locally on the developer's machine. There is no managed cloud version, no shared backend, no remote agent execution. A future hosted service may eventually provide cross-machine sync of workflows, prompts, and project configuration; that is out of scope for v1.
- **Claude harness slash commands through the ordinary message composer.** A plain send to a Claude agent means “send this text to the model,” including text beginning with `/`; it never implicitly invokes a Claude-local command. Switchboard-owned prompts use the `/` picker, while any future Claude-command execution requires an explicit, separately-labelled action. Other adapters retain their documented native CLI behavior.
- **Pricing tables / dollar normalization for pay-as-you-go users.** v1 does **not** ship per-model pricing tables to derive dollars from token counts. Dollar cost is surfaced where the harness itself reports it (subscription Claude's `total_cost_usd`) and quota / rate-limit signals are surfaced where harnesses report those (Codex answers a direct account query for every quota it meters); auth modes that don't carry these signals simply show no cost figure, which is correct — not an error. This is a load-bearing product decision: it shapes the cost / quota surface (see §7 "Per-agent status and actions") and removes the maintenance burden of keeping pricing tables current with vendor releases.
- **Authentication policing.** Switchboard is **auth-agnostic** at the application layer: it invokes each harness CLI and lets the CLI own its auth (interactive login, API key, Vertex, etc.). Switchboard does not enforce any particular auth method, does not store or inject credentials, and does not block agent creation on auth grounds. A logged-out harness is discovered reactively — the user sends, the turn fails in the transcript with an adapter-authored actionable message naming the **verified** recovery command (`claude auth login` — top-level `claude login` does not exist; `codex login`; run `agy` interactively, which has no login subcommand) — and the user signs in and sends again. There is no proactive banner, no per-agent auth status icon, and no agent-creation gate **during work**. Proactive install/auth status lives in exactly two **opt-in** places, both built on a shared `HarnessStatusList` (install-probe + best-effort auth-presence ✓/✗, re-probed on mount and on window refocus): the **no-project orientation surface** (a welcome page explaining projects + agents, with a "Supported CLIs" table) and a **Settings → Agents → "Supported CLIs"** section. Neither interrupts nor goes stale, so they don't reintroduce the removed mid-work banner. Vocabulary: user-facing copy says "tool"/"CLI" for the product and "agent" for an instance of one running in a project; "harness" is internal-only.
- **Raw token counts in the UI.** Token usage is plumbed through the normalized event stream (and used to compute context utilization) but is not surfaced as a UI affordance for users in v1. The user-facing cost / quota surface is dollars (Claude Code, via `total_cost_usd`) or rate-limit / quota signals (Codex, via the account quota read). See §7.
- **Cross-harness dollar normalization.** Switchboard does not synthesize a single "total spend" number across a mixed-harness project. Claude Code's dollars and Codex's rate-limit signals live in different billing realities (separate vendors, separate auth tiers, different metering models per §2 below); aggregating them into one number would mislead. Per-agent and per-project aggregates within a harness are architecturally permissible; cross-harness aggregation is not. (v1 does **not** surface a per-agent cost *total* on the agent card — that accumulating, resets-on-reopen figure read as a running total but wasn't one, so it was removed; per-turn cost renders inline per-message on real-spend turns instead. See §7.)
- **Multi-agent parallel writes to project files.** A general property of any multi-agent setup; out of Switchboard's ownership. Users running multiple agents that write to the same files at the same time accept the conflict risk; resolving such conflicts is the user's responsibility (typically via git, file scoping, or workflow design that serializes writes).

## 3. Core concepts

| Concept | Definition |
|---|---|
| **Working directory** | An on-disk directory (typically a git repo) where Switchboard does its work — the agent's spawn cwd. Each project records its own as a canonical path on its index row; **Switchboard writes nothing into it.** Zero or more **projects** point at the same one. |
| **Project** | A named, task-scoped grouping of agents + workflow runs + runtime state, hosted within a working directory. (Workflow *definitions* are **user-global** — one set shared across every project; projects own workflow *runs* — the in-flight invocations against their agents.) Each project has a UUID (`ProjectId`) and a user-supplied name (unique within its directory; can collide across directories). Multiple projects can coexist in the same working directory, allowing the user to run separate workstreams (backend / frontend / planning / etc.) on the same repo simultaneously. Project-specific state lives at `<store>/projects/<project-id>/` (see directory layout below). |
| **Agent** | A Claude Code, Codex, or Antigravity session within a project, with a user-assigned name. Each agent has a persistent harness session under the hood, identified by a `session_locator` on its registry record (a UUID for Claude/Antigravity; a thread-id + partition-date for Codex). All three harnesses keep their locator wholly on the record — pre-generated at creation (Claude) or captured at runtime (Codex/Antigravity). Agents are bound to their project, not directly to the directory. |
| **Primitive** | An atomic operation Switchboard provides for a workflow to compose: spawn agent, send message, auto-forward output, fan-in with template, pause for user input, iterate over a list. Six exist in v1; see §4. (Saving and invoking a reusable workflow is the composition layer over these primitives, not itself a primitive — see §5.) |
| **Workflow** | A named, parameterized composition of primitives — for example "fan-out review and aggregate." Defined as a YAML file in the **user-global** workflows folder (`<config-dir>/workflows/`); workflows are reusable templates shared across every project, like prompts (rationale below). Invoked by name with arguments against a specific project (its `agent` inputs bind to that project's agents). |
| **Prompt template** | A named prompt definition resolved by ID at routing time. Used as message content (sent to an agent) or as a wrapper applied around aggregated outputs before forwarding (used in fan-in; see §4 Primitive 4). |
| **Prompt provider** | A source of prompts Switchboard resolves IDs against. Two implementations ship in v1: `local` (file store) and any registered MCP-server provider. Addressed by prefix (e.g. `local:code-review`, `tiddly:code-review`). See §6. |
| **Routing** | Message passing between agents. Includes fan-out (one source, many recipients), fan-in (many sources, one recipient, with template wrapping), and sequential handoff. |
| **Harness session** | The underlying Claude Code, Codex, or Antigravity session that backs an agent. Persisted on disk by the harness; resumed via `--resume` (or `--conversation <uuid>` for Antigravity). |

A note on terminology: "session" in the agent ecosystem is overloaded. Switchboard uses **project** for its task-scoped workspace concept (multiple projects per working directory) and reserves **session** to mean the underlying harness session backing a single agent.

### Why multiple projects per working directory

A single working directory (a git repo) often hosts multiple in-flight workstreams: planning a feature while implementing another, backend changes alongside frontend changes, several `plan-*.md` documents being drafted in parallel. Switchboard accommodates this by letting the user create multiple **projects** under the same working directory — each with its own agents, workflows-in-flight, and state. Switching the displayed project in the UI is a display change only; the other projects keep running in the background (workflows don't pause, agents don't unsubscribe), whether they live in the same working directory or another one the user has added. v1 is single-window; multi-window is not in scope.

### Directory layout

**Switchboard writes nothing into a working directory.** All Switchboard-owned state is user-global, under the OS config dir. A working directory holds the user's code and nothing else of ours, so deleting a worktree, moving a checkout, or `rm -rf`-ing a clone costs no project state — the conversations survive and the project simply reports its directory as unavailable until it is re-pointed.

This replaces an earlier design in which each directory owned its projects under `<directory>/.switchboard/`. That layout made a directory self-contained and portable, which sounded right and cost more than it returned: deleting a worktree silently destroyed its conversation history, and cross-project features had to open N directories to answer one question. The old layout is gone — no code reads it, `switchboard_core::paths` deliberately holds no constant for it, and a one-off tool (`crates/migrate`) is the only thing that knows its shape.

The shape (illustrative):

```
~/.config/switchboard/          # user-global (illustrative Linux/XDG path; resolved via the `directories`
│                               #   crate — on macOS ~/Library/Application Support/switchboard/)
├── config.yaml                 # personal preferences + prompt providers (local_prompt_dirs, mcp_providers — §6) + agent access (agent_access — §7)
├── prompts/                    # default local prompt store (built-ins are baked-in read-only — §6)
├── workflows/                  # user-global workflow definitions (YAML), shared across every project
├── workspace.yaml              # app-managed **view-state only**: which projects are archived.
│                               #   Nothing here is load-bearing — losing it costs arrangement, never a project.
├── window.yaml                 # macOS window size and position; follows the dev-isolated config dir
├── locks/                      # cross-process harness session locks, one file per (harness, session, cwd).
│                               #   Deliberately NOT dev-isolated: a dev build and the installed app must
│                               #   contend on the same file or neither sees the other (see session_lock.rs)
└── store/                      # the project store — the source of truth for what exists
    ├── store.yaml              # schema marker, checked fail-loud
    ├── projects.jsonl          # global index: { id, name, created_at, directory } — one file for
    │                           #   every project across every working directory
    └── projects/
        └── <project-id>/
            ├── config.yaml     # per-project config, incl. a working-directory recovery copy (never read at runtime)
            ├── instance.lock   # flock — one Switchboard process per project at a time
            ├── registry.jsonl  # agent registry (appended on register, rewritten on rename/remove)
            ├── journal.jsonl   # append-only user sends, outcomes, and durable turn links
            ├── pins.jsonl      # mutable message-pin identities; no message content
            ├── sessions/       # per-agent stream-only metadata: a last-write-wins snapshot
            │                   #   (<agent-id>.meta.json) + a per-turn cost/overage append-log
            │                   #   (<agent-id>.turnmeta.jsonl). Session identity itself lives on the
            │                   #   registry record (session_locator); link sidecars are gone.
            ├── attachments/    # files dropped onto a send, staged here and referenced by absolute
            │                   #   path; reference-GC'd on load. Per-project so project delete
            │                   #   reclaims them with a plain directory removal
            └── runs/           # workflow-run records
```

**A project's working directory is a path on its own row.** An earlier layout kept a separate catalog of directory identities that projects referenced by id, on the theory that a moved folder should be a one-row repair. The index is one file rewritten whole and atomically, so that bought nothing, and the indirection created failure states (a dangling or duplicated identity) that ordinary use never produced but every reader had to handle. Now the row says where the project lives, the wire reports one flag — does that folder currently exist — and repairing a moved folder is `set_project_directory` on the project the user is looking at. The store migrates the old layout in place on first open.

Everything under the config dir is local-machine runtime data. It is outside any repo, so there is nothing to `.gitignore`.

Switchboard is **single-instance**: launching it again focuses the running window rather than starting a second process, so there is exactly one writer of `workspace.yaml`. The per-project `instance.lock` (below) remains as defense-in-depth for the pathological case of two processes (e.g. a dev build alongside the bundled app); multi-window is out of scope for v1.

**What's project-scoped vs user-global:** agents, runtime state, workflow runs, and harness session links are project-scoped — each project has its own. Workflow *definitions* and prompt providers (local directories + MCP servers) are **user-global** — defined once at the user level and available in every project regardless of directory (see §6). Rationale: agents and runtime state are about *the work in progress*; they belong to the project. Workflow and prompt libraries are personal, portable, parameterized templates — a workflow's `agent` slots bind to whatever project it runs against — so one definition serves every project; they belong to the user.

### Working directories and the workspace

The store owns every project; a working directory is one of the store's own records, not a place state is kept. Switchboard presents every project across every directory as a single flat list — the user opens Switchboard and sees all of them at once, each labelled with its directory, without choosing a directory first. That list comes straight from the store index, so it renders identically whether or not any directory currently resolves.

**A project whose directory is gone still lists, renames, archives, and deletes.** Only *dispatch* needs a working directory (it is the agent's spawn cwd), so everything else works on a project whose checkout was deleted — the row shows why it can't run and offers the repair, instead of vanishing. This is the concrete payoff of the move: under the old layout, deleting a worktree deleted its history.

`workspace.yaml` is **view-state only**: the set of archived project ids. Nothing in it is load-bearing — the store records what exists, so a lost or corrupt `workspace.yaml` costs the user their archived choices and never a project. That is precisely what makes best-effort loading safe. Archived-ness is per-install rather than travelling with the project, which is the accepted trade for its working when a directory is offline.

There is no separate "add a directory" step: creating a project names the folder it works in, and the folder exists in Switchboard only as the paths its projects record. **There is no "remove directory"** for the same reason — cleanup happens through the project archive/delete affordances. Pointing a project whose folder moved at its new location (`set_project_directory`, one project at a time) exists as a backend command; the UI affordance for it is a planned follow-up.

**Conversation source of truth — a split.** Switchboard stores no agent content **as transcript history** — the unified transcript's agent side always comes from the harness session files (one scoped exception below). But the harness session files do not hold *everything* either: they cannot faithfully represent the user's side of a multi-agent conversation — a fan-out replicates the user's prompt across every recipient's file, and an instantly-cancelled send is written to none. So the model is a split:

> **Scoped exception — workflow run checkpoints (M6).** Workflow run checkpoints (`projects/<project-id>/runs/<run-id>.jsonl`) may store **bounded resolved outputs** — the text one workflow step forwards into a later step — needed to resume deterministic workflow execution after a crash. This is *not* the transcript store this invariant protects: it is per-run runtime data, never rendered as conversation history, scoped to text that entered a workflow's output scope (text-only, no thinking/tool output), and discarded with the run. It exists because a workflow's `forward_from`/fan-in must re-feed an earlier turn's output on retry, and the harness session file cannot be joined back to a specific dispatcher turn (the dispatcher `turn_id` and the harness file's turn ids are different id spaces — see §7 and the M6 plan). Capturing the resolved text at completion is the deterministic, harness-agnostic alternative to a fragile order-based disk re-derivation.

- **Switchboard owns the user's side** — a per-project append-only **conversation journal** (`projects/<project-id>/journal.jsonl`) recording each *send* (prompt + recipient + any **attachments** the user dropped on it + a `send_id` that groups a fan-out's recipients; written **when the turn starts**, one record per recipient) and an *outcome marker* for every **non-completed** turn — failed or cancelled — (outcome metadata only, including the failure reason; never agent content). Attachments are part of the user's side: the `Send` record stores the clean prompt plus a structured list of staged files (each a `label`, `kind`, absolute `path`, and original name), while the agent receives those paths appended to the prompt as a footer at dispatch time. The staged files live in the per-project `attachments/` dir (above) and persist as durable conversation content; a load-time reference-GC pass deletes any staged file no longer named by a `Send` record (orphans from a staged-but-unsent drop), and a fan-out's N records all reference the one shared staged file. The send record is written **fail-closed, immediately before the harness subprocess is spawned**: if it can't be persisted, the turn does not start (a silently-lost send would surface as an assistant reply with no user message above it). A turn that *fails to start at all* — the harness errored before any stream — gets a `Failed` outcome marker too, so it shows as a failed turn rather than an orphaned send. **Durable history begins when a turn starts, not when the user hits Send:** a message still queued behind a busy agent is live-UI-only and lost on restart (the queue is in-memory), and a queued message removed before it starts is never journaled. A third record — a **`TurnLink`** — is written at a **content-bearing** turn's terminal (completed **or** failed-with-content) carrying that turn's durable `hydration_key`; it is the send↔turn join key. This does **not** breach "never agent content": a `hydration_key` is a harness per-message *identifier* (normally Claude's first assistant `message.id`), not a response or tool call — the same category as the `message.id` the per-turn telemetry store already keys on. See §7 "Sends and turns."
- **The harness session files own the agents' side** — agent-produced content (responses, tool calls) for **completed** turns, read on hydration.

Alongside the journal, Switchboard keeps a small **per-agent stream-only-metadata cache** (`projects/<project-id>/sessions/<agent-id>.meta.json`). It is not conversation content — it's a last-known snapshot of metadata that lives *only* on the live event stream with no harness-file equivalent (today: Claude's rate-limit / overage payload and context window), so it would otherwise vanish on restart. Written last-write-wins on each such event and re-read on project open; the rate-limit payload carries an "as of …" qualifier, while the context window is rejoined only to its exact final assistant message id and matching model. Harness-agnostic and keyed on `AgentId`; best-effort, not load-bearing: a missing or corrupt cache degrades to absent telemetry, never a failed load. A sibling **per-turn telemetry store** (`projects/<project-id>/sessions/<agent-id>.turnmeta.jsonl`) carries stream-only *per-turn* cost + overage attribution — an **append-log** (one record per real-spend turn, keyed on the harness per-message id), distinct in shape from the last-write-wins `.meta.json` snapshot — re-joined onto the matching hydrated turn on reopen so a past turn's inline cost / "using credits" marker survives restart (no backfill of pre-feature turns). Same best-effort posture. See `docs/harness-behavior.md` §3.1 (the event ⟂ on-disk parity classes), §3.1-cost (the per-turn join), and G13.

The two sources **partition** by turn outcome (a completed turn's content comes from the harness file; a failed or cancelled turn's marker comes from the journal — the harness file is not consulted for it), and are **correlated by a durable key-join where one exists, positional order otherwise**. Each content-bearing turn's `TurnLink` matches its harness turn to its send by `hydration_key`, so a stray/extra/missing harness record can no longer shift a *different* send's grouping — the failure mode of the old count-only correlation. Turns and harnesses with no such key (Antigravity, pre-feature history, in-flight turns) fall back to the positional path, which correlates by order and is where the residual positional edge-cases live. The unified transcript is the merge: user messages from the journal (grouped by `send_id`, rendered once — a fan-out is one "User → B|C" entry, not one per recipient), completed-turn content from the harness files, and failed/cancelled markers from the journal. One refinement for an **attached** session whose history predates journaling: those turns have no `Send`, so their user prompts are read from the harness file instead (the merge partitions at the agent's first journaled send — see §7 example 6). What shows after restart for a non-completed (failed or cancelled) turn is therefore exactly what the *harness* persisted: Switchboard adds no agent content of its own, and the merge renders whatever assistant content the harness session file holds, with the journal's outcome marker overlaid by timestamp. Claude Code and Codex persist **nothing** for an aborted turn (their session files stop at the last completed turn), so those show the marker only; a harness that *does* persist partial content would show it automatically, above its marker, with no special handling. Antigravity is such a harness: since `agy` 1.5.22 a stopped turn's partial reply is saved, and the loader reads it as an agent turn (`harness-behavior.md` §1.5). The live session always shows partial output from Switchboard's in-memory stream buffer, which is discarded on restart; "open session file" exposes the raw harness content. (Worked examples: §7 "Unified history after restart".) After restart a partially-queued fan-out shows only the recipients whose turns actually started (e.g. "User → A" if B was still queued) — intended, since B never received the message. A per-agent "what this agent saw" view can still read a single harness file verbatim (including the user message as that agent received it).

**Default project on first init.** When a working directory is initialized for the first time, Switchboard auto-suggests creating one project named after the directory's basename (e.g., directory `switchboard` → suggested project name `switchboard`). The user can override the name or skip and pick later. Rationale: removes friction on first use; the implicit assumption is that users who don't multi-project still get a usable default.

**Project name uniqueness within a directory** uses the same canonicalization as agent names (per §4 Primitive 1): hyphens normalized to underscores, lowercased, for the uniqueness check only — `feature-a` and `feature_a` collide; `feature-A` and `feature-a` collide. Stored verbatim as the user typed.

**Project lifecycle — rename, delete, archive.** A project can be renamed, archived (hidden from the default list, reversible), or deleted from the projects sidebar. The sidebar lists projects under an `Active | Archived` toggle and a name/directory search filter. Project row actions are inline and hover-revealed; rename is triggered by double-clicking the project name.

- **Rename** changes the display name in place (same per-directory uniqueness rules as agent names), dual-writing the canonical `config.yaml` and the `projects.jsonl` index entry.
- **Archive/unarchive** flips the user-global view-state above; it is display-only — it never stops a running agent or touches the project's files, and works for offline directories.
- **Delete** is hard and irreversible: it drains the project's agents, then removes `<store>/projects/<id>/` (config, registry, journal, sessions, attachments, runs) and its `projects.jsonl` index entry. It **never** touches the working directory, sibling projects, or harness-native session files (`~/.claude/…`, `~/.codex/…`) — so each agent's own session history survives; only the journal's failed/cancelled outcome markers are genuinely lost. The index-entry removal is the commit (the project stops listing); the directory removal is best-effort, leaving a benign unreachable orphan on the rare failure rather than surfacing an error.

Agent-level deletion (remove/reset from the agent sidebar row) is the shipped `remove_agent`; broader history-retention/tombstone semantics remain unspecified and out of scope.

## 4. Functional primitives

These six primitives cover everything Switchboard needs to do at the functional level. Workflows compose them. (Saving and invoking a reusable workflow is the composition layer over these primitives, covered in §5.)

### Primitive 1 — Spawn an agent

Create a new agent within a project. User specifies:

- Agent type (Claude Code, Codex, or Antigravity).
- Name (free-form label).
- Optional initial prompt (sent as the first message after spawn to prime the agent with role context, project background, or any other instructions the user wants in place before the first real turn). Authored like any other prompt — free-form text or a fully-qualified prompt ID resolved through the prompt-provider system (§6).
- Optional working directory override (defaults to project working directory).

Agent names are restricted to `[A-Za-z0-9_-]+` at creation; this avoids ambiguity when names appear as template variable identifiers (Primitive 4) or in file paths. Two agents in the same project whose names differ only in hyphen vs. underscore (e.g., `reviewer-a` vs `reviewer_a`) are not allowed — agent names must be unique after normalizing hyphens to underscores, since both forms collapse to the same template-variable identifier in fan-in contexts (Primitive 4).

The harness session ID is captured and persisted. The agent is now part of the project and can receive messages and participate in workflows.

### Primitive 2 — Send a message to one or more agents

User specifies:

- Recipients (one or more agents).
- Prompt template (a fully-qualified prompt ID, e.g. `local:code-review` or `tiddly:code-review`) and/or free-form text.
- Optional parameters for the prompt template.

The composed message is sent to each recipient. If recipients are multiple, this is a fan-out: each agent receives the same message and runs independently.

Typical uses include multiple reviewers on the same diff, second opinions on a plan, and parallel solution exploration.

This primitive is **synchronous from the human's perspective** — the human sends the message, the agents start working. The human can then watch any agent's output, switch between them, or walk away.

### Primitive 3 — Auto-forward an agent's output

A subsequent `send` step references the latest completed output of one or more upstream agents and composes them into the new message body. The composition follows a canonical text shape (see `docs/workflow-spec.md` §`send` `forward_from`) so the receiving agent sees clearly delimited source content.

Used for sequential handoff (planner → implementer with the plan as input) and for agent-driven fan-out (planner → multiple implementers in parallel, one reviewer → multiple follow-up reviewers, etc.). The forwarding is resolved when the upstream agents' referenced turns reach a terminal state — if a referenced agent is still mid-turn, the dependent `send` waits for it (the dependency-resolution mechanism of §7 "Agent contention"). (Implementation note: this is a step-time composition by the workflow interpreter, not an event-driven hook configured on the upstream agent.)

**This is the same primitive the manual compose bar exposes** (§7 "Composing and dispatching messages" Source) — auto-forward is not workflow-only. The workflow interpreter and the manual compose-and-dispatch surface drive one dependency-resolution mechanism; a workflow `send` with `forward_from` is the recorded form of a user manually forwarding one agent's output (including its not-yet-finished output) to another. See the binding principle in §7.

Output is scoped to the current workflow run — see `docs/workflow-spec.md` §"Output scope" for the rule (helpers see only turns dispatched by this workflow run and observed reaching terminal state via a synchronization step).

### Primitive 4 — Fan-in with template wrapping

Configure: when all of agents A, B, ..., N finish their current turns, combine their outputs into a single message using a wrapping prompt template, then send to agent X.

Wrapping templates receive agent responses through two helper functions exposed by the workflow DSL — `aggregated_responses(agents)` returning the canonical text shape (the default for cross-platform prompts that take a single text-blob argument), and `responses_from(agents)` returning a name → text mapping the workflow author iterates in workflow-rendered text (an inline `text:` step or a `template_vars` binding) for custom per-agent formatting — the prompt receives only the resulting string. For a named prompt the workflow binds the rendered string into a step-local `template_vars` slot; an inline `text:` step renders the helper directly. Agent names containing hyphens are normalized to underscores in mapping keys. See `docs/workflow-spec.md` for the exact surface, including the canonical text shape and the name-collision rules.

This is the most behaviorally-rich primitive. It implies waiting on multiple agents, accumulating their final responses, applying a template, and dispatching. Failure handling (one agent crashes mid-workflow) is covered in section 7. Output is scoped to the current workflow run — see `docs/workflow-spec.md` §"Output scope".

### Primitive 5 — Pause for user input

Pause workflow execution and wait for the user to respond. The workflow step specifies:

- Optional context message shown to the user (often a wrapping prompt referencing prior agent outputs — "here's what the reviewers said; what direction do you want to take?").
- Optional pre-configured recipient — an agent that the user's response will be dispatched to. The user just types; they don't have to remember which agent the message goes to.
- Whether the input is required (default: yes — skipping cancels the workflow; if `false`, skipping proceeds with empty input bound to `{{ user_input }}`).

When the workflow reaches this step, Switchboard fires the OS-native notification (per §10), suspends workflow execution, and surfaces the compose bar pre-targeted at the configured recipient. The user composes their response using the same compose-and-dispatch semantics as §7 (free-form text, optionally combining a prior agent's output, optionally wrapped in a prompt). Their typed text becomes available to subsequent steps as `{{ user_input }}`.

When `recipient` is set, the pause step also implicitly waits for the recipient's turn (dispatched from the user's input) to reach terminal state before the workflow proceeds. Rationale: pause-with-recipient targets exactly one agent, so there is no fan-out parallelism to preserve, and the natural user expectation is to see the agent's response before continuing. Authors wanting fire-and-forget after a pause should drop `recipient` and write a separate `send` step that uses `{{ user_input }}`. See `docs/workflow-spec.md` §`pause_for_user` for the full lifecycle including the no-recipient and skip cases.

This makes the human-in-the-loop framing explicit at the workflow level, not just implicit at the workflow's end: a workflow author can encode "do these autonomous steps, then pause for me to weigh in, then continue" without forcing the user to remember to manually trigger the next phase.

### Primitive 6 — Iterate over a list

Repeat a sub-sequence of workflow steps once for each item in a list supplied at invocation time. The workflow step specifies:

- The iteration variable name (e.g., `milestone`, `task`, `target`).
- The input list to iterate over (a workflow input, e.g., `{{ milestones }}`, supplied by the user at invocation).
- The sub-sequence of steps to run per iteration. Steps inside the loop body use the existing primitives (send, auto-forward, fan-in, pause for user input).

The iteration variable is bound for each iteration's body and available in template substitution (e.g., `prompt: "{{ execute_plan_prompt }}", context: "milestone {{ milestone }}"`).

Used for milestone-based work, per-target processing, or any "do this whole sub-workflow once per item in a list" shape — for example, a plan-then-implement-and-review workflow that should run once per milestone in an implementation plan.

**Deliberate v1 scope:**

- **Bounded over a list only.** No "iterate until condition X" — that requires conditionals (deferred to v2; see §11).
- **Failure halts the whole workflow.** A step failure inside iteration N halts the workflow; the user resolves it (retry, abandon) just like any other step failure. No "skip to next iteration on failure."
- **No cross-iteration state.** Each iteration is independent. `{{ user_input }}` from a pause-for-user-input step in iteration 2 doesn't see iteration 1's input. This keeps scoping rules simple.
- **No nested loops in v1.** Outer-only iteration. Nested iteration is a v2+ consideration.
- **Lists are static, supplied at invocation time.** The list isn't computed from a prior step's agent output — that opens dynamic-allocation questions out of scope for v1.

### Execution model: implicit DAGs

The primitives compose into DAGs (directed acyclic graphs): fan-out runs nodes in parallel, fan-in synchronizes them, sequential steps sequence in order, and iteration replays a sub-DAG bounded by a static list. The runtime must therefore handle parallel dispatch within fan-out and proper synchronization within fan-in — not just walk the YAML top-to-bottom and serialize all dispatches.

The DAG is conceptual, not declared. The runtime never sees explicit edges like "task A depends on task B" the way an Airflow DSL would express them. Instead, the graph emerges implicitly from which agents each step references — recipients of a `send` step, agents listed in a `wait_for_all`, agents whose outputs are template variables in a fan-in. The runtime can read off the parallelism and synchronization it needs from those references; it doesn't need a separate dependency declaration.

A general-purpose DAG scheduler (topological sort over arbitrary node dependencies, dynamic scheduling) is **not** required for v1. A step-based interpreter that supports parallel dispatch within fan-out and proper synchronization within fan-in is sufficient for the six primitives above. A general DAG model is a possible v2+ direction if workflows ever grow arbitrary inter-step dependencies.

## 5. Workflows

A **workflow** is a named, parameterized composition of the primitives in §4, defined as a **user-global** YAML file in the OS config dir's `workflows/` folder (shared across every project, like prompts — see §6). Invoking a workflow fills in its parameters and runs it against a specific project (its `agent` inputs bind to that project's agents).

Workflow definition format (illustrative; the authoritative schema is `docs/workflow-spec.md`):

A workflow **hardcodes the prompts its steps run** as literal ids (`prompt: "builtin:code-review"`); a prompt is never a user-selected input. A prompt's user-fillable arguments are **auto-derived** from the resolved prompt and offered as form fields at invocation, while author-wired `template_vars` hold only **computed bindings** (workflow expressions the user can't type, e.g. `aggregated_responses(...)`). The example below fans `builtin:code-review` out to the reviewers, then hands the aggregated feedback to a primary agent via an inline `text` step.

```yaml
name: review-and-recommend
description: Send a message to multiple reviewers, aggregate, send to primary.
inputs:
  primary_agent: agent
  reviewer_agents: [agent]
steps:
  - send:
      to: "{{ reviewer_agents }}"
      prompt: "builtin:code-review"   # code-review's optional `context` arg is auto-derived
  - wait_for_all:
      agents: "{{ reviewer_agents }}"
  - send:
      to: "{{ primary_agent }}"
      text: |
        Here's feedback from several reviewers:

        {{ aggregated_responses(reviewer_agents) }}

        Let me know what your recommendations are.
```

When invoked, Switchboard prompts the user for each declared input plus any auto-derived prompt arguments (here, `code-review`'s optional `context`), then executes the steps.

The example above uses `aggregated_responses(...)` — the helper that returns the reviewers' outputs pre-formatted in a canonical text shape — because typical aggregation prompts (especially cross-platform ones like `tiddly:ai-review-feedback`) take a single text-blob argument. A sibling helper `responses_from(...)` returns the same data as a name → text mapping the workflow author iterates in workflow-rendered text (an inline `text:` step or a `template_vars` binding) for custom per-agent formatting — the prompt receives only the resulting string. See `docs/workflow-spec.md` for both.

The DSL exposes both `wait_for` (single agent) and `wait_for_all` (multiple agents) as synchronization steps. See `docs/workflow-spec.md` for their exact semantics, including behavior when no in-flight turn exists at the synchronization point.

The DSL exposes fan-in as `wait_for_all` + a `send` step (using either helper above) — the wait and dispatch phases are separate steps for readability and flexibility, not because fan-in is itself a composition of other primitives.

### Authoring

Workflows are authored as YAML files in the user-global `workflows/` folder under the OS config dir (shared across every project, like local prompts; see §3 / §6 for the rationale). Settings surfaces the folder path with an "Open" action; the user drops files there (or uses "Copy to my workflows" on a built-in). There is no directory-picker step in Switchboard's UI; the location is conventional.

Authoring is intentionally file-based. The user edits workflows in whichever editor they prefer (Vim, VS Code, etc.); Switchboard's UI reads the files but does not include an editor of its own. The supported authoring path for new users is to point an existing Claude Code, Codex, or Antigravity agent at `docs/agent-instructions/workflows.md` and have it generate a starter workflow from a description (per §2 "Agent-friendly authoring"). Hand-authoring against the DSL spec works too for power users.

v1 ships with a small library of built-in workflows (review-and-recommend — review in parallel, aggregate, hand to a primary; review-and-reconcile — fan-in review, analyze, then a round-trip discussion back to the analyst) as starting points; users can copy or fork these to author their own.

Users without an existing harness installation outside Switchboard can use a Switchboard-spawned agent itself to author a workflow from the instruction docs — agents Switchboard manages are full Claude Code / Codex / Antigravity sessions and can read project files normally. Hand-authoring against the DSL spec also works for power users.

Workflow files are **user-global** — one workflows folder under the OS config dir, parallel to user-global prompts, shared across every project in every working directory. A workflow you author once (say a review fan-out) is invocable everywhere without redefinition. This is symmetric with prompts on purpose: both are personal, portable, parameterized templates. A workflow's `agent`/`[agent]` inputs are named slots bound to a project's real agents at invocation, so the definition is not tied to any one repo's agent names — the same `review-and-recommend` runs against any project's roster.

## 6. Prompts and prompt providers

> *Scope note: this section covers prompts only. Model-invoked MCP tools and Claude Code skills remain configured per-agent, not per-Switchboard. See "Cross-agent normalization" below for the boundary.*

A **prompt** is a reusable, optionally parameterized text template — for example, "Review the diff focusing on `{{ focus }}`." Workflow files and slash commands reference prompts by ID. The *prompt text* lives in a **prompt provider**; the *workflow* lives in the workflow file. Switchboard reads workflow files, resolves prompt IDs to prompt content via the configured providers, and applies templates with substitution.

### Providers

Two providers ship in v1:

- **Local file store.** Prompts authored as files (markdown body with YAML frontmatter for metadata: name, description, arguments). Resolved across an ordered list of user-configured directories (`local_prompt_dirs` in config — see "Configuring prompt providers" below), defaulting to the OS-conventional app data directory. This lets a power user keep their personal prompt library in their own git repo (e.g. `~/repos/my-prompts/`). The local store is the lowest-friction way to author a prompt and the mechanism Switchboard uses to ship example prompts.

> **Prompt providers are global.** A configured local directory or MCP provider is available across **every** project, regardless of which working directory the project lives in. Prompts are a personal library, configured once at the user level — not a per-directory or per-project concern. (An earlier draft scoped prompt config per working directory; that was dropped as needless complexity for a use case v1 doesn't have. Repo-shipped, git-tracked team prompts can return later as an additive feature without changing this global model.)
- **MCP-server provider.** Resolves IDs against any MCP server the user has configured that exposes prompts. [Tiddly](https://tiddly.me) is the canonical example and the development reference, but the integration is generic: pointing Switchboard at a different MCP prompt server is a configuration change, not a code change.

### Authoring a local prompt

A local prompt is a single file. Example (`~/.config/switchboard/prompts/code-review.md`):

```markdown
---
name: code-review
description: Ask an agent to review the current diff against a checklist.
arguments:
  - name: focus
    description: Optional focus area for the review.
    required: false
---
Please review the current uncommitted changes in this repository.

{% if focus %}Focus area: {{ focus }}{% endif %}

For each issue, identify the file, the concern, and a suggested fix.
```

Local prompts are authored file-first, the same as workflows: edit them in whichever editor you prefer (Vim, VS Code, etc.), optionally have an existing Claude Code, Codex, or Antigravity agent generate a starter from `docs/agent-instructions/prompts.md`. Switchboard reads the files and surfaces them via slash-command autocomplete; in v1 it does not provide an in-app editor for prompts (see "Future direction: prompt library view" below for what changes in v2+).

**Frontmatter spec for v1:**

| Field | Required | Notes |
|---|---|---|
| `name` | yes | Slug. Matches MCP's `prompts/list` `name` field and Claude Code's skill `name` field. Used as the suffix in `local:<name>` references. |
| `description` | yes | Short human description. Matches MCP standard. |
| `arguments` | optional | Array of `{name, description, required}`. Matches MCP standard. All arguments are treated as strings in template substitution; typed arguments may be added later if needed. No `default` field in v1 — local frontmatter intentionally mirrors MCP's surface so prompts move cleanly between providers (open question 10.8). |
| `tags` | optional | Array of strings. Matches Tiddly's tag extension. Reserved for future library/browse views (see "Future direction" below); v1 does not use them in the slash-command UI. |

This minimal set mirrors the MCP `prompts/list` standard, plus Tiddly's tag extension as a superset, so prompts move cleanly between local and MCP storage. Other metadata fields (title, owner, etc.) are explicitly out of scope for v1.

**Skill-file compatibility.** Because the frontmatter shape (`name` + `description` + body) is identical to a Claude Code skill's frontmatter, a skill `.md` file can be dropped into a Switchboard prompts directory and used as a local prompt as-is. The semantics differ — a skill is invoked by the model mid-turn within a Claude Code session, whereas a Switchboard prompt is dispatched by the user via slash command — but the file format is the same, and skill bodies typically read as instructions that work fine when sent as a user message. (The reverse — a Switchboard prompt with `arguments` working as a Claude Code skill — does not hold; skills aren't parameterized.)

### Configuring prompt providers

Both local prompt directories (`local_prompt_dirs`) and MCP-server providers (`mcp_providers`) are declared in **user-global** YAML config — `~/.config/switchboard/config.yaml` (path resolved per OS via the Rust `directories` crate). There is no directory- or project-scoped prompt config: a provider configured here is available in every project the user opens.

**Example config:**

```yaml
# A list of directories Switchboard scans for local prompts, in declared
# order. If unset, defaults to [<OS-conventional path>]. Power users can
# point at a personal git-managed prompt library here.
local_prompt_dirs:
  - ~/repos/my-prompts-library      # personal git-managed library
  - ~/.config/switchboard/prompts   # OS-conventional default; explicitly include if you want it

# MCP prompt servers, added via Settings → Prompts → "Add prompt server". Only non-secret
# config lives here; credentials (a pasted bearer token, or OAuth's client
# registration + tokens) are stored in the OS keychain — never in this file.
mcp_providers:
  - name: tiddly                    # the prefix (tiddly:my-prompt)
    transport:
      type: http
      url: https://prompts-mcp.tiddly.me/mcp
    auth:
      type: oauth                   # browser sign-in (OAuth + dynamic client
                                    #   registration); an absent auth: key means
                                    #   bearer — a token pasted into the form

  - name: my-team-mcp               # bearer-mode provider: no auth: key
    transport:
      type: http
      url: https://mcp.example.com/mcp
```

**V1: all MCP servers are added through one generic form, with two auth modes.** Settings → Prompts offers an "Add prompt server" form (name + URL + an authentication mode); the non-secret config is written to `config.yaml` and credentials live in the OS keychain, never in `config.yaml`. **Bearer** is a token the user pastes (for Tiddly, a Personal Access Token minted in Tiddly's own UI/CLI) — the path for servers without OAuth support and for headless use. **OAuth** (`auth: { type: oauth }`) is browser sign-in per the MCP authorization spec: Switchboard discovers the server's authorization server (RFC 9728/8414), dynamically registers a client (RFC 7591, reused across sign-ins), and runs an Authorization Code + PKCE flow against an ephemeral loopback listener; sign-out clears tokens but keeps the registration. The integration is fully generic — no server-specific knowledge lives in Switchboard; a server advertises its own scopes via `scopes_supported`, and a per-provider `scopes:` override exists as an escape hatch. This delivers the browser-login/no-token-handling experience the earlier-planned "Connect Tiddly" preset was for, through the generic form; a named preset remains possible post-V1 sugar. **stdio MCP providers** are deferred (V1 is HTTP-only); a `transport: { type: stdio, … }` entry is not yet supported and can return additively without changing the config model.

Bearer and OAuth credentials remain logically keyed by provider, but a release
build persists the complete logical map as one cached, versioned Keychain item.
This keeps repeated provider and OAuth reads in memory after one aggregate load
and prevents Keychain authorization prompts from multiplying with provider
count. The cutover from the older per-provider format is intentionally breaking:
users reauthenticate once, and the aggregate store never reads or deletes the
old entries. After confirming the new credentials work, users may remove those
obsolete entries manually in Keychain Access. Debug builds retain their separate
plaintext development store.

### Addressing prompts

Providers are addressed by a short prefix in prompt IDs:

- `local:code-review` — resolves against the local file store.
- `tiddly:code-review` — resolves against the MCP server registered under the name `tiddly`.

The prefix is the user-chosen registration name for an MCP-server provider, so a user with two MCP prompt servers configured can address both unambiguously. The `local` prefix is reserved for the built-in local store.

### Resolution rules

- **Workflow files require explicit prefix.** Every prompt reference in a workflow is fully qualified (e.g. `local:code-review`, `tiddly:code-review`). This keeps workflow files portable: a workflow shared between projects always resolves to the same prompt source, regardless of how the receiving user has their providers configured. There is no concept of a "default provider" for unprefixed lookup in workflow files.
- **Prefixed lookup is strict.** A prefixed ID resolves only against the named provider; if not found, it errors. No cross-provider fallback.
- **Local-store resolution.** Each directory in the user-global `local_prompt_dirs` is checked in declared order. Default if not configured: `[<OS-conventional path>]` (e.g. `~/.config/switchboard/prompts/` on Linux, resolved via the Rust [`directories`](https://crates.io/crates/directories) crate). A prompt with the same name in an earlier-listed directory shadows later ones — intentional, lets a personal library override a shipped-defaults library, etc. The first resolved directory is also the creation destination shown in Settings → Prompts, opened in Finder, and used by “Copy to my prompts” and the authoring instructions. Copying into an unwritable destination fails rather than falling back to another directory.
- **Interactive UI ergonomics.** When the user types a slash command in the message bar, the UI may provide autocomplete across all configured providers and may accept a bare name if it matches exactly one provider's prompt. This is a UI-layer affordance only — it does not affect how workflows or other persisted artifacts reference prompts.
- **Prompt versioning is out of scope for v1.** Workflow references resolve to whatever the provider returns at invocation time; if a Tiddly prompt is edited, every workflow referencing it picks up the new version on the next invocation. Recovery and history are deferred to the upstream tool — Tiddly's own version history for hosted prompts, git for local prompts.

### Prompt arguments

Prompts can declare arguments (per the frontmatter spec for local prompts, or per the MCP `prompts/list` response for MCP-served prompts). At routing time:

1. Switchboard discovers a prompt's arguments from its provider (frontmatter for local; `prompts/list` for MCP).
2. The user (or the invoking workflow) supplies values for each argument.
3. **For MCP-served prompts**, Switchboard calls `prompts/get` with the supplied values; the MCP server renders the template and returns the rendered text.
4. **For local prompts**, Switchboard renders the template itself with MiniJinja (see "Wrapping templates" below for the Rust templating choice) and produces the rendered text.

The agent only ever sees the final rendered text — neither the template nor the arguments. This is what makes the "prompt-provider configuration lives in one place" property work across harnesses (see "Cross-agent normalization" below).

This separation between provider and workflow is intentional: a prompt store is a prompt store, not a workflow engine. Encoding control flow ("run agent A, then fan out to B and C, then aggregate via template D") in a stored prompt would stretch the store out of shape. Workflows are programs; prompts are data.

### Cross-agent normalization

Switchboard resolves prompt IDs itself and sends agents the rendered text as a plain message — the agent never sees the MCP call, the provider, or the arguments. The useful side effect: prompt-provider configuration lives in *one place* (Switchboard) and uses the same lookup and invocation surface across every agent backend. A user's prompts (Tiddly, another MCP server, or the local store) work the same way with every agent, without configuring the prompt source in any harness. (The actual rendered text can differ — local prompts render via MiniJinja, MCP-served prompts render server-side; portability across providers is bounded by the shared template-feature subset captured in 6.1.) This is especially useful for harnesses whose native MCP prompt support is limited or absent — Switchboard gives them a Claude-Code-style prompt library experience without requiring native support.

What this does **not** cover:

- **MCP tools.** Tools are invoked by the model mid-turn, not by the user pre-turn. Switchboard cannot proxy them; tools (e.g. an Atlassian MCP server, Google Drive integration) must still be configured in the underlying agent. **One narrow exception:** where a harness ships a *built-in* tool server behind a per-invocation CLI flag, Switchboard can govern whether it loads — currently only Claude's browser tools (`--chrome` / `--no-chrome`, §9), from a user-global preference sampled per turn. Switchboard still neither proxies nor owns the server; it only decides whether the harness enables its own. **A second exception:** Switchboard turns off its own MCP server (agent access) for every Claude Code and Codex run it starts, matching any configured server named `switchboard` or at this instance's address. Claude Code gets a `deniedMcpServers` list through `--settings`; Codex gets `-c mcp_servers.<name>.enabled=false` for each matching entry in `/etc/codex/config.toml` and `~/.codex/config.toml`, the files Codex loads on every run. Antigravity has no per-run option, so its agents keep the server if the user registered it there. Beyond these two, externally configured MCP servers remain harness-owned.
- **Claude Code skills.** Configured in Claude Code itself (`~/.claude/skills/`, project `.claude/skills/`); Switchboard does not mediate them. **Auto-invoked skills do work normally in Switchboard-spawned sessions** because default `claude -p` loads the user's full environment — the model can discover and invoke skills mid-turn just as it would interactively. The *user-invoked* side of skills (`/skill-name` as an explicit command) is currently unavailable due to a `claude -p` limitation; see §9 passthrough and [docs/research/archive/claude-code-headless.md](research/archive/claude-code-headless.md).
- **Per-agent setup in general.** Authentication, permission flags, hooks, and MCP tool registration remain the underlying harness's concern.

Switchboard normalizes the *user-invoked prompt* surface across agents. Model-invoked capabilities (tools, skills) and harness-level configuration are still per-agent.

### Wrapping templates

Wrapping templates (used for fan-in) are the prompt — from any provider — or inline `text:` that receives agent responses. The workflow author feeds them via a DSL helper: `aggregated_responses(agents)` for a canonical text blob (bound into a `template_vars` argument or dropped into inline text), or `responses_from(agents)` for a name → text mapping iterated in workflow-rendered text. The template uses **Jinja2-compatible syntax**, rendered via [MiniJinja](https://github.com/mitsuhiko/minijinja) (a native Rust templating engine by the author of Jinja2, designed for Jinja2 compatibility — chosen so prompts move cleanly between Tiddly's Jinja2 and Switchboard's local rendering without surprises).

The most common shape uses `aggregated_responses` and a single text argument — works with any cross-platform prompt that takes a string:

```jinja
The following are reviews from multiple agents:

{{ feedback }}

Summarize the recommendations and identify points of agreement and
disagreement.
```

For full formatting control, iterate the `responses_from` mapping yourself in the workflow's **rendered text** — an inline `text:` step, or the `template_vars` binding that feeds a prompt argument:

```jinja
{% for name, response in responses_from(reviewers).items() %}
## {{ name }}

{{ response }}

{% endfor %}
```

The `aggregated_responses` case binds a **string** into a `template_var` (`feedback` above) that the prompt then interpolates. The `responses_from` case iterates the mapping in the workflow's own text to produce that string. Either way the workflow engine renders the helper **before** the prompt runs, and a named prompt receives only the finished **string** — never the mapping itself (so a bare `{{ responses_from(...) }}` stringifies the map; iterate it first).

**Resolved in `docs/workflow-spec.md` §Templating** (MiniJinja subset, available variable scopes, built-in template functions).

### Future direction: prompt library view

v1's prompt UX is slash-command-driven — the user types a slash command in the message bar, autocomplete suggests prompts across configured providers, and the prompt is sent to the agent. This is the minimum surface to make prompts useful.

A richer **prompt library view** is plausible for v2+: a "Prompts" panel that lists all prompts from all configured providers, lets the user filter by provider or tag, search by name/description/content, and edit local prompts in their editor (or open Tiddly-hosted prompts in Tiddly via deep link). This is what makes the optional `tags` field in the local prompt frontmatter useful — v1's slash command picker doesn't need them, but a library view does.

The schema and provider model already accommodate this; v1 just doesn't ship the UI. Keeping the data shape compatible (mirroring MCP's prompt schema + Tiddly's tag extension) is what makes it cheap to add later.

## 7. User-facing model

This section describes the conceptual user experience. The desktop form factor and frontend stack are documented in §10 (Form factor and distribution).

### Project list

The user opens Switchboard and sees a single flat list of all their projects, drawn from every working directory they've added, each project labelled with its directory. They open one, create a new one in any of their directories, or add another working directory. Projects from a currently-unavailable directory still appear, marked unavailable, with the option to remove the directory from the list. A project is bound to a working directory; switching which project is displayed is a display change only — projects in other directories keep running in the background (see §3).

### Inside a project

The user sees a **single unified transcript view** for the project — every turn from every agent appears in one chronologically-ordered stream, with each turn attributed to the agent that produced it (name + harness badge). Tool calls, errors, and per-turn metadata (cost / context utilization) nest under the turn they belong to. The user reads the project's conversation flow as one timeline; "Agent X responded at 10:02, then I forwarded to Agent Y at 10:03, then Y responded at 10:04" is legible at a glance without manually correlating across panes. The user's **own** messages appear **once** in this timeline regardless of how many agents received them — a single fan-out send to several agents is one "User → B|C" entry, not one per recipient (the user's side of the conversation is Switchboard-owned; see §3 and "Cancelling a workflow or turn" below). A fan-out's N responses render as **one group** at the send's point in the timeline, laid out **side-by-side** (one card per recipient, collapsing to a vertical stack on narrow viewports) — a horizontal layout *within* a single timeline entry, which preserves the single-stream model rather than departing from it.

A **per-agent overview sidebar** lists every agent in the project with its real-time operational state — name, harness badge, status (idle, processing, waiting on tool, errored), and context utilization. **Quota is not one of these per-agent fields.** It sits in a **Usage limits** section pinned to the bottom of that sidebar, below the roster, carrying one card per harness, because a quota belongs to the account the harness is logged into rather than to an agent or a project: per-agent cells published one account-level fact once per agent, each as stale as that agent's last turn. The section shows the newest reading whatever produced it, persists user-globally, and dates every reading in its tooltip. **The two harnesses reach it by different contracts, and collapsing them into one is how the bugs this replaced got written.**

- **Claude** is *reported to*. Its stream payload is a partial view of the account — the model-gated weekly cap is absent unless that turn ran on a gated model — so **each window is retained and ranked on its own** rather than as part of a whole reading; replacing the held set wholesale deleted a cap that was still in force. A window's warning tone comes from the delivering payload naming it as refused, **excluding turns that are being served on overage credits**, which carry the same refusal status while work still succeeds. **Nothing ever asks Claude anything**: there is no query for this, so its card is exactly as stale as the last Claude turn that streamed a reading, and opening the panel does not refresh it.
- **Codex** is *asked*. One account query returns every quota at once, so the reading is complete and replaces the held one whole. A quota's warning tone is our own inference from the measured percentage reaching 100%, not something Codex stated — it does send a reason code and we deliberately ignore it. The query runs after every turn whatever its outcome, and when the panel is opened — the panel is the only consumer of the reading, so it asks for its own refresh rather than being warmed at launch.

**Agent cards themselves default to collapsed**: the roster is a scannable list of who is in the project and what each one is doing, and the quota that was once the reason to keep a card open no longer lives there. Per-turn cost is **not** a sidebar field — it renders inline next to the message that incurred it, and only on turns with real, user-billed spend (see §2). Agent row actions expose session controls such as open session file, reset/remove, and cancel in-flight turn. (Fork is a row action for **Codex agents only**. A Codex fork exists as soon as Codex creates it, so the card's menu can create one idle without sending anything. A Claude fork can only materialize as a turn, so for Claude it lives in the compose bar as a send-time option only; see the Fork bullet under "Per-agent status and actions".) The right sidebar switches between this agent-management surface and a project-scoped **Pins** reading surface. Each pin renders the complete user or agent message with the transcript's Markdown, reasoning, and tool-call components and can be collapsed independently; navigation back to the transcript is a secondary action. A user prompt is pinnable once; each recipient response in a fan-out is independently pinnable, while the fan-out aggregate is not. Locating a pin uses the transcript's normal find/jump path, including restoring the target pane and expanding compact content. Pins store only durable message identities and timestamps in `pins.jsonl`, never copied response content, so the harness transcript and conversation journal remain authoritative. A live send identity may migrate to its harness hydration identity only when the association comes from that same live turn or a durable `TurnLink`; positional transcript correlation is display-only and can never resolve or migrate a pin. The Agents and Pins modes remember separate widths.

Agent cards report operational and hydration health, including history that
could not be recovered. They do not aggregate best-effort transcript parser
warnings. A recoverable diagnostic appears only on the transcript item whose
degraded data the parser can identify; unowned salvage diagnostics remain
developer-facing rather than painting the whole agent as unhealthy.

**No singleton "active" or "focused" agent.** All agents in a loaded project are equally first-class. The compose bar picks recipient(s) explicitly per send (single agent or multi-select) — no agent is the default recipient by virtue of being "viewed." Users may colloquially think of one agent as primary (e.g., the implementer in a review workflow) and others as secondary (the reviewers), but the architecture does not encode this — it's a label, not a structural concept.

Agents in v1 are **project-scoped** — they're created within a project and stay there. Cross-project / global agent templates are a planned future direction (tracked in §11) — for example, a personal "writing editor" persona that knows your voice and applies across blog posts, docs, and emails, or a "domain expert" persona carrying institutional knowledge (a regulatory framework, your team's architecture conventions, a research methodology) reusable in any project that touches the area. Optionally these could be surfaced via semantic search over the project context, suggesting which template fits.

### Reading mode

Sometimes the user wants to *watch* a project run without being in a position to act on it — following a long fan-out, or reading back through a finished conversation. **Reading mode** is the per-project posture for that: it hides the compose box, and it asks Switchboard to treat the user as though they were not in the project at all.

That second half is the point. Completion notifications are normally skipped for the project on screen — the transcript is right there — so a user watching project A gets no alert when A finishes, which is precisely when they want one. With reading mode on, A's completion follows the same rule as any other project: it notifies if the user has enabled "also notify me about other projects while I'm using Switchboard". Reading mode does not override that preference; if it is off, Switchboard says so where the toggle is rather than quietly ignoring the setting.

Everything else keeps working: live streaming, panes, pinned messages, the sidebars, and — importantly — the workflow progress view, which occupies the compose slot and is often the very thing being watched.

Reading mode **turns itself off when the project goes quiet**, at the same moment the completion is delivered, because that is when the user has something to act on again. It can also be turned on for a project that is already finished (reading a long transcript without the compose box in the way), where it simply stays on until the user turns it off or until later work starts and settles. It is per-project, in-memory, and does not survive a restart — a posture, not a preference.

For users who adopt this posture on every send, a Settings toggle (**"Turn on reading mode automatically when I send"**, under Notifications, off by default) enters reading mode automatically whenever a send is dispatched or a workflow run is launched in a project. What persists is only that *policy* (`auto_reading_mode` in the user-global `config.yaml`); the per-project posture itself stays in-memory and still ends the same way — the project going quiet, or the user toggling it off.

### Per-agent status and actions

Each agent's operational state is surfaced in the **overview sidebar** (per "Inside a project" above). State includes:

- **Status**: working, waiting, last turn failed, or idle; when several apply, the first in that order wins. The card shows the status on its own row below the context bar (in the bar's place when the card has none, and above the expanded details), only when there is one, so the card grows by that row; the model and effort chips stay visible in every state. **Working** covers a running turn, including a compaction or a context report, a send from the compose bar from the moment it is sent, queued or not, and an MCP send from when the dispatcher accepts it (after any wait for a forward's sources); a workflow send counts from its turn start. The card turns a violet ring around the harness icon and shows "Working" with the running turn's elapsed time; the pane headers' member chips show a spinner. **Waiting** means a send to this agent is due once other work finishes: a held forward, or a later send step of a running workflow. The card turns a slower, dashed gray ring and shows "Waiting for" and the agents; the pane chips show a still clock. For a held forward the card names the sources that are not idle, plus any in a project the window hasn't opened, and all of them if none is left while the forward is still held; for a workflow, the working agents of its current step, or the workflow when none is working. A forward an MCP client holds is not shown, because the window never learns of it (`docs/backlog.md`). **Last turn failed** lasts until the agent's next turn starts, and its tooltip gives the reason. A cancelled turn is not a failure, and a context report neither sets nor clears it, since it is the diagnostic a user opens to investigate one. The status is not stored, so a failure is not shown after a restart.
- **Model**: the model identifier the harness reported on this dispatch (e.g. `claude-sonnet-4-5`, `gpt-5-codex`, `gemini-3.7-flash`).
- **MCP servers / skills**: counts of configured MCP servers and discovered skills for the agent's harness, loaded from per-harness config files and skills directories on each dispatch (see §9 for the per-harness paths). Display-only; failures degrade to empty counts.
- **Context utilization**: % of model context used, derived from the newest non-streaming usage-bearing agent turn's post-turn parent occupancy and that exact turn/model's reported context window. Whole-dispatch billing totals (including auxiliary/subagent work) are not context occupancy. A streaming turn leaves the last completed value visible; once terminal telemetry arrives, missing, turn/model-mismatched, overflowed, or numerically impossible data clean-hides rather than falling back to an older turn, guessing, or clamping. Surfaced as a progress bar so the user can see when an agent approaches the auto-compact threshold. Per-harness availability — see "Per-harness sidebar surface" below.
- **Rate-limit / quota signal**: harness-asymmetric per the v1 cost surface (§2). **Account-scoped, so it is not a per-agent cell**: it renders once per harness in the sidebar's Usage limits section pinned below the roster, from the newest reading any agent on that harness reported in any project. Claude contributes its window map plus a current overage status, Codex its account-wide quota percentages — **not** a per-turn dollar figure. Per-turn cost is a *per-message* surface in the transcript (shown only on real-spend turns), not a sidebar cell; there is no per-agent cost total on the card. Per-harness availability — see "Per-harness sidebar surface" below. **No raw token counts are surfaced in the UI for any harness** — the underlying tokens are plumbed through the normalized event stream and used to compute context utilization, but the user-facing surface is dollars (Claude, per-message) or quota (Codex), not "X input tokens." See §9 for the normalized event vocabulary.

#### Per-harness sidebar surface

Different harnesses expose different telemetry. The sidebar fields below are intentionally asymmetric — empty cells reflect what the harness itself emits (or doesn't), not Switchboard scope:

| Field | Claude Code | Codex | Antigravity |
|---|---|---|---|
| Status | ✓ | ✓ | ✓ |
| Model | ✓ | ✓ | ✓ |
| Overage status (current) | ✓ | — | — |
| Quota % (window used) | ✓ | ✓ | — |
| Context after last turn (%) | ✓ | ✓ | — |
| Environment inventory (MCP servers, skills, and the rest) | ✓ | ✓ (subset) | ✓ (names only) |
| Context breakdown (on demand) | ✓ | — | — |

**Per-asymmetry rationale**:

- **Overage status (current)** — only Anthropic's stream reports `isUsingOverage`, so the sidebar shows whether the agent is *currently* spending overage credits (Bucket-A "as of now" state). The per-turn dollar figure (`total_cost_usd`, drawn from the Agent SDK credit pool post-2026-06-15) is **not** a sidebar cell — it renders inline next to each message and only on real-spend (overage) turns, because subscription Claude's `total_cost_usd` is a notional API-equivalent figure, not money charged unless the agent is in overage; showing it on every turn would imply spend that didn't happen. Codex (subscription auth) surfaces no dollar number (OpenAI's subscription billing is quota-based, shown as Quota %); Antigravity surfaces no usage/cost/token data at all (it is a thin client to a server-side agent — all accounting is server-side and never written to disk).
- **Quota %** — both Claude and Codex report window usage, in different shapes. Codex's `RateLimitEvent` carries `primary` / `secondary` windows labeled from `window_minutes`; Claude's carries a `unifiedWindows` map, and every **recognized** key in it renders as its own meter (5-hour, weekly all-models, and a model-gated weekly cap). Keys outside that list are dropped rather than labelled by guesswork, so a window a future plan adds does not appear on its own. Claude's map is **undocumented**, found by probing rather than from any published contract, so a live test guards it; see [harness-behavior.md](harness-behavior.md) §3.12 for the key map. Antigravity exposes none.
- **Environment inventory** — one row rather than the separate MCP-count and skill-count cells this matrix used to list, because that is what ships: the counts survive only inside the row's collapsed summary line. It reports what the harness actually loaded, rather than how many things it has: MCP servers with live status and config scope, custom agents, plugins, memory paths, skills, tools, slash commands, and the run settings. Claude reports all of it in `system/init` (stream-only, so it is persisted and shown with an "as of" qualifier after a restart); Codex reports a subset from its rollout — skills with descriptions, the approved-command allowlist, and the run settings — and **records tool names in `world_state` (unread) but no tool or MCP status**, so its MCP names come from config with no status dot. Every list collapses to a count line and expands; nothing the harness reports is withheld for being long.
- **Context breakdown** — what is *in* the context window, per category and per item, as opposed to how full it is. Claude only, on demand; see the per-agent action below.
- **Context after last turn (%)** — Claude binds the stream's `result.modelUsage.<model>.contextWindow` to the final parent assistant's exact resolved model id and divides the final parent call's post-turn occupancy by it; the usage-map key may add the observed `[1m]` context qualifier, but persisted provenance remains the assistant model used by the transcript. Codex enriches both operands from the session file's per-turn records. Antigravity's transcript carries no token/context data, and while its control stream's `result.usage` does report raw token counts, no **context window** appears anywhere — so it cannot compute the ratio. If upstream telemetry adds a context-window field, the asymmetry closes.

Antigravity's model cell comes from `SessionMeta`, parsed from the user-settings envelope. Environment lists MCP server names from `~/.gemini/config/` and skill names from the five standard folders and `~/.gemini/config/plugins/` (see the [SessionMeta source table in §9](#sessionmeta-per-harness-sources)). Neither list reports runtime status. The sidebar hides the cost, quota and context cells. Antigravity account quota is available through MCP on request and has no sidebar meter ([Harness behavior](harness-behavior.md) §3).

Empty rows are not Switchboard-side roadmap items — they reflect what the underlying harness emits. If a harness adds a telemetry field upstream, the sidebar surface follows.

Each agent also exposes user actions from the sidebar row and, where relevant, from its turns in the unified transcript:

- **Fork** — create a new agent branched from the current state. Native in Claude Code via `--resume` + `--session-id` + `--fork-session` (the forked id is caller-controlled). Because a Claude branch can only come into existence *as a turn* (the CLI refuses a promptless fork — harness-behavior §3.5), Fork is a **send-time action on the send button itself** — its second half, a branch icon (`⇧⌘↵`) — and, for Claude, not an agent-row action: with a single Claude Code or Codex agent selected, pressing it creates `<name>-fork`, places it in its own pane without moving any other agent (splitting the unified view keeps every agent it showed in the first pane; a fork is not a layout gesture, unlike the header's "+"), moves the compose selection to it, and dispatches the message as the branch's first turn. There is no armed state; choosing to branch and sending are one action. Available in plain compose mode and with a saved prompt. A prompt fork renders **before** it branches — a fork is a registry append, so branching first and then failing the render would leave a visibly empty agent that received nothing — and nothing is cleared until the send has actually dispatched, so a refused fork costs the user nothing. Because that lifecycle spans two awaits (the render can open a browser for an MCP sign-in and wait minutes) it outlives its own compose bar, which is remounted on every project switch: single-flight, the outcome message, the "your composer was consumed" reconciliation, and whether recipient targeting is frozen are therefore all derived from one project-scoped operation claim rather than mirrored in component-local state. **A sign-in wait has no bound** — its callback and token exchange are timed out, but the credential commit behind them deliberately is not, so it can never report a failure it didn't have. The composer therefore offers **"Stop waiting"**, which releases *Switchboard's* compose operation only: it does not cancel credential persistence, which may still succeed, and every continuation re-checks that it still owns the claim after the sign-in wait — the only await abandonment is permitted during — so a late completion acts on nothing (past that point ownership is stable, and a registered branch's first message dispatches unconditionally). Do not "fix" this with a backend timeout. A composer that changed while the render was open **aborts** (nothing is committed yet, so dispatching text the user has since replaced would branch onto content they abandoned); one that changed after the branch was registered still dispatches — abandoning it would leave a promptless fork — and keeps the newer draft and recipients, saying so. **Not** available while composing a workflow (a workflow is N sends; which one branches has no answer) or with a prompt whose fields are filled from another agent (that composes server-side on an unbounded hold, so a branch would sit promptless or register against a long-stale gate). **Hidden**, not disabled, for Antigravity recipients, multi-recipient selections, an agent with no session yet, attached forward sources (Fork and Forward are both send modifiers and don't compose), a send already in flight, or a parent that is mid-turn (a mid-turn snapshot would inherit a synthesized "No response requested." stub in place of the parent's in-flight answer). **This reverses an earlier decision to keep it visible-but-disabled with an explanatory tooltip.** That reasoning held for a labelled chip, where the label is what teaches; as an unlabelled icon a dimmed half is unclickable noise that explains nothing. The explanation did not disappear with it — the keyboard shortcut stays live in every one of those states, and refuses with the reason rather than silently swallowing the keystroke, which is where a user who expected Fork actually finds out why they can't have it. The mid-turn block is re-checked authoritatively when the send dispatches, and that in-process look is now backed by a **cross-process advisory lock**: every turn holds one keyed on `(harness, session locator, cwd-namespace)`, and an unmaterialized fork additionally holds its **parent's** for the whole of its first turn — so a second Switchboard instance (a dev build alongside the installed app, which share the harness's session files even though their stores are separate) is refused rather than slipping through. Holding the parent's key makes the rule **symmetric**, which the in-process gate alone was not: a parent cannot start a turn while a branch is materializing from it, just as a branch cannot materialize while the parent is mid-turn. A message to the parent is refused meanwhile (the user resends), for the branch's whole *first* turn: after materialization the branch never reads the parent's file again and takes only its own key. A writer Switchboard does not run — a bare CLI invocation, a third-party automation — takes no such lock and can still slip through, yielding that stub rather than corruption. **Codex forks eagerly instead.** Switchboard creates the fork with a promptless `codex exec fork`, holding the parent's session lock only while Codex creates it (about a second), registers it as an ordinary Codex agent, and then sends the message as its first ordinary turn, which takes only the fork's own key. A message to the parent is refused only during creation. The lock can be that short because creation is where Codex picks the cut-off in the parent's file that the fork re-reads on every turn, and appends never change the bytes before it. The fork's pane shows its earlier conversation as soon as it exists: its rollout stores a pointer into the parent's instead of a copy, and the transcript loader follows it. **Codex also has Fork as a row action**, in the agent card's menu: it creates `<name>-fork` idle in its own pane and sends nothing, which Claude cannot do. It applies the compose Fork's project and agent conditions through one shared helper (the folder is available, the project's history has loaded, the agent has a session and is idle). The history condition matters more here than in the compose box: a fork made while the project is loading could show no earlier conversation and no error, and a menu fork sends no turn that would trigger a later reload. While Codex creates the fork, the item holds the project's compose operation claim, so the compose bar is disabled for that second instead of a compose send to the parent being refused with "resend". The claim ends once the fork exists. Its earlier conversation then loads in the background, a reread of the whole project, with the fork marked as loading its history so only sends to the fork, and workflow runs, wait; that also keeps the read from overlapping the fork's own first turn. The compose Fork instead waits for that read before sending, because it sends to the fork immediately. The item is also unavailable while a workflow is running in the project: a step sent to the original during creation would be refused, and a refused step fails the run. Workflow Run waits in turn while the item is creating a fork, and while any agent's history is loading. While another operation holds the claim (a send waiting on a browser sign-in holds it with no bound), the item is disabled and says so. Antigravity: not available. Per-harness ground truth in [harness-behavior.md](harness-behavior.md) §3.5.
- **Compact context** — ask the harness to summarize the conversation so far and continue from the summary, the headless equivalent of the interactive `/compact`. **Claude and Codex** (`supports_manual_compaction`): Claude through `-p "/compact"`, which its CLI intercepts locally, and Codex through a short-lived `codex app-server`, because `codex exec` cannot compact. Antigravity answers a `/compact` *prompt* with a fabricated success rather than a refusal, so it doesn't get the action (the matrix in §9 and [harness-behavior.md](harness-behavior.md) §3.9). It behaves like a send: an idle agent starts it at once, a busy one queues it in FIFO order behind the in-flight turn and any earlier queued sends, and Stop / cancel-send cancel it — no confirmation dialog, no disabled-while-busy state. A second entry point at the top of the agents sidebar compacts every eligible agent at once, behind a two-click confirm that names the count; it skips agents whose latest action is already a compaction, agents never sent anything, agents whose history hasn't loaded, and harnesses that can't compact, and includes hidden and busy agents. The live transcript gets a small row. For Claude it carries the before/after token counts, which are also the only source the sidebar's context bar has for that turn. Codex measures nothing before a compaction, so its row is the label alone, but it reports the compacted size and the bar drops to it. After a restart only the harness's own marker remains (for Codex, a label with no summary, because Codex encrypts it), carrying the compacted size so the bar keeps reading it. **A compaction is invisible to forwarding** — a forward from a compacting agent waits for it and then resolves exactly as if the agent were idle, reading the latest real answer from disk, because a compaction changes how the conversation is *stored*, never what the agent last *said*.
- **Context breakdown** — ask the harness what is occupying the agent's context window, and show it per category and per item: system prompt, tools, MCP tools grouped by server, custom agents, memory files, skills, messages, free space. **Claude only** (`supports_context_report`), and the other two are excluded for different reasons: **Codex** answers a `/context` prompt from the model with an invented breakdown whose every figure reads like a measurement (probed — [harness-behavior.md](harness-behavior.md) §3.9), while **Antigravity** has no headless `/context` at all (its print mode refuses it — §5.1). It costs nothing — the CLI answers it locally with no model call — but it still writes to the session file, so it queues behind in-flight work like any other turn rather than running beside it. It is **not conversation**: no transcript row at any phase, which is why its outcome lives on the panel instead. The measurement is durable in the harness's own file and re-read on reopen, always labelled with when it was taken, since every turn after it makes it more wrong.
- **Open session file** — open the underlying harness JSONL session file in the user's default editor for inspection or external tooling.
- **Reset / remove** — clean up the agent (CRUD-y; not enumerated in §4 primitives, just a UI affordance).

### Composing and dispatching messages

The user's core action — whether typing a fresh message, forwarding an agent's output, or invoking a saved workflow — is one primitive: **compose a message and dispatch it to one or more agents.** The composition has three components:

- **Source.** What is being sent — any combination of: free-form text the user types, and/or the output from one or more agents (latest turn by default; the user can pick a specific earlier turn). When multiple sources are combined, the optional wrapping prompt is the natural way to control how they're stitched together via template variables. When a source agent is *mid-turn* at send time, the send waits for that turn to complete and forwards its finished output — a cross-agent dependency handled by the dependency-resolution layer described under "Agent contention" (shared with workflows). The whole forwarding capability — both waiting on an in-flight source and forwarding an already-completed one — lands in M6; no forward capability existed before it.
- **Optional wrapping.** A prompt template from any provider (e.g. `local:code-review`, `tiddly:ai-review-feedback`) that the source(s) are rendered into. May be invoked via slash command in the message bar; the UI may accept a bare name if it matches exactly one configured provider (see §6 resolution rules).
- **Recipients.** One or more agents to receive the (possibly wrapped) message — picked explicitly per send via a recipient picker on the compose bar. No agent is the implicit default; the picker preselects whichever agent the user last sent to (a UI ergonomic, not a semantic privilege). Multi-select picks any combination of agents in the project. A send to N recipients creates N independent **turns** (see "Sends and turns" below). Each recipient's current model and effort are captured when the send is submitted, so queued work keeps the selection the user chose for it even if either axis is switched before the turn starts. If a recipient is busy with an in-flight turn, the message is **queued** for that agent rather than refused — it dispatches automatically when that agent next goes idle (see "Agent contention" below), and the queued state is visible inline. Recipients that are idle at send time start immediately, so a single send can have some turns running and others queued.

**Sends and turns.** A *send* is one dispatch action — one compose-bar submit (or, later, one workflow step) — and may target one or more recipients. Each recipient's resulting request→response cycle is a *turn*. A multi-recipient send therefore produces multiple **independent** turns, one per agent, that succeed, fail, or are cancelled independently of one another. There is no aggregation across the turns of a manual send; combining several agents' outputs into one downstream message is a workflow concern (§4 Primitive 4 — fan-in).

**Switchboard never silently discards user-authored text.** If the user removes a queued message before it dispatches, its text returns to the compose bar for editing or re-send rather than being lost.

These three components compose freely. Typing a fresh message is just user text + no wrapping + one recipient. A fan-out is user text + optional wrapping + many recipients. Forwarding an agent's output is the agent's turn + optional wrapping + other agents. A **workflow** is the saved (and possibly sequenced) version of one or more of these compositions — see "Invoking a workflow" below.

This compose-and-dispatch surface is also where truly ad-hoc aggregation happens. "Aggregate whatever agents are running right now" is not a workflow — workflows declare their participants up front, even when those participants are supplied dynamically as an invocation-time list. For one-off cases (the user manually kicked off three agents, wants to gather their outputs once they finish), the compose bar is the right surface: pick the source agents, pick a wrapping prompt, dispatch to the recipient.

### Invoking a workflow

A workflow is the **saved, named, optionally sequenced and autonomous version of compose-and-dispatch.** A single-step workflow is functionally identical to a manual send — just persisted under a name for reuse. A multi-step workflow (e.g. fan-out → wait → fan-in → dispatch) adds sequencing and autonomous execution: the user invokes once, the workflow runs through multiple compose-and-dispatch steps automatically.

A workflow is invoked by name. Switchboard prompts for the workflow's inputs (which agents to use, which prompts, any free-form context). The user confirms; the workflow launches and runs autonomously.

### Watching a workflow run

Workflow turns appear in the unified project transcript as they happen — each turn attributed to its producing agent — so the user reads the workflow's progress as a single timeline. The overview sidebar shows real-time per-agent status (which agents are still running, waiting, or have completed their step) alongside cost / quota state. Workflow execution proceeds independently of the user's scroll position or interaction — agents keep running in the background regardless of where the user is reading. When a workflow **completes** or **fails** (its two terminal states), or pauses on Primitive 5 (waiting for user input), the user is notified via OS-native notification (per §10 Form factor). A run's terminal is not its own notification: it folds into the project's single completion notification, which fires when **nothing is left running in the project** — so a run finishing while an agent is still working stays quiet until that agent does too. Suppression follows the same rule as any completion (see "Reading mode" above): nothing is sent for the project on screen, and other projects follow the user's "also notify me about other projects" preference. User-initiated **cancellation** does not notify (it is intentional), and a crash-**interrupted** run does not notify (it has no live process; it is surfaced in the run indicator on the next app start instead). Notification permission is requested contextually at first invoke, not at cold startup.

A **workflow-progress surface** — in v1, an **app-global run indicator in the top bar** that expands to a run list — shows each active workflow's name, current step, total steps, and per-step status. The indicator is app-global (it lists runs across every loaded project, not only the active one) because runs proceed in the background regardless of which project is in view; it disappears when no run is active, interrupted, or retained-failed. The run's *substance* is in the unified transcript, so this surface is a lightweight orchestration tracker, not a content view. Multiple workflows can be in flight simultaneously (when they target disjoint agents — see "Agent contention" below); the surface lists each. When a workflow is paused on Primitive 5 (waiting for user input), the surface shows "step N of M — waiting for your input." For workflows using Primitive 6 (iterate over a list), the surface shows the iteration dimension as well, in the user's own vocabulary — e.g., "iteration 2 of 3 (milestone = "implement-handlers"), step 3 of 8" — using the loop variable name and value the workflow declared. On return after walk-away, this is the first thing the user sees: any workflow that was interrupted is surfaced with the same step (and iteration) detail and options to retry or abandon (see "Walking away" below).

### Agent contention

Switchboard enforces **one in-flight turn per agent** at the application layer. The contention check is a single rule applied at the dispatcher, but it surfaces differently depending on the source:

- **UI compose-bar dispatch:** a send to a busy agent is **queued**, not refused. Switchboard keeps a per-agent FIFO queue; when the agent's in-flight turn reaches a terminal state, the next queued message dispatches automatically. The queued item owns a transient snapshot of the current model and effort at submission; switching either axis afterward affects later sends, not work already in line. The queued message is visible inline ("queued — agent X is busy") and the user can remove it before it dispatches (its text returns to the compose bar per "Composing and dispatching messages"). The queue is **per-agent and in-memory** — queued-but-undispatched messages and their selection snapshots do not survive an app restart, consistent with in-flight turns (which also don't).
- **Workflow-step dispatch:** there's no compose-bar UX to gate; the dispatcher refuses the step with a clear error ("agent X is busy, currently running step N of workflow P") and the workflow halts on it as a step failure. This applies uniformly to `send` steps and to `pause_for_user` Mode-2 dispatches — see `docs/workflow-spec.md` §`pause_for_user` for the Mode-2 retry rule (re-enter the pause UI with prior `user_input` pre-filled; require explicit re-submit). The per-agent queue is a *manual-send* convenience; a workflow step fails fast on contention rather than queuing, so an autonomous collision surfaces to the user instead of silently serializing.

The per-agent FIFO queue (manual sends) orders *independent* messages to a single agent; it never makes one message wait on another agent's response. Cross-agent **dependency chaining** — e.g. "send agent A a message built from agent B's not-yet-produced output" — is a distinct, higher layer: a **dependency-resolution mechanism** that holds a message *outside* any agent's queue, waits for the referenced agent's turn to reach a terminal state, then resolves the reference with that turn's real output and dispatches the (now fully-resolved) message into the target agent's lane. The two layers are complementary, not competing: the per-agent FIFO is the contention substrate that gives cross-agent parallelism (independent sends to A and B run concurrently, each in its own lane); the dependency layer sits on top and decides *when* a message is allowed to enter a lane.

**Forward sources may be cross-project.** The ↪ Forward picker offers the current project's agents and panes, plus a `Projects` section listing every other project in an available directory. A source from another project holds, resolves, and composes exactly like a local one; the *recipient* project always owns the send, so the held forward and the resulting turn render there. Each source carries its owning project on the wire (agent id alone names no project to open), which is what lets a source resolve when its project was never opened this session — a chip restored after a restart, for example. Two consequences worth stating: a source's failed/cancelled latest-turn note is read from **its own** project's journal, not the recipient's; and browsing another project's roster in the picker is a **read**, never a load — a project is opened (and locked) only when the user actually picks from it.

**Binding principle — the dependency layer is shared between manual compose-and-dispatch and workflows; manual sends are first-class users of it, not a workflow-only capability.** A workflow is "recorded manual steps" (see "Invoking a workflow"), so any dependency a workflow's auto-forward / fan-in primitives (§4 Primitives 3–4) can express must also be expressible interactively from the compose bar — otherwise workflows would be strictly more powerful than the manual surface they claim to record, which breaks the model. Concretely: if a user, in the conversation, asks to forward agent B's response to agent A while B is still streaming, the system holds A's send, waits for B's current turn to finish, then forwards B's completed output to A (the overwhelmingly-expected behavior — the user wants the *finished* response, not a mid-stream snapshot). This is the same auto-forward edge a workflow `send` step expresses; the manual compose bar and the workflow interpreter must drive one mechanism, not two.

**Sequencing.** v1 builds these in layers: the per-agent FIFO contention queue lands first (M4.4 — manual sends to a busy agent wait for *that* agent), and is the necessary substrate regardless of what sits above it. The dependency-resolution layer lands with the workflow engine milestone (M6), and is exposed to manual compose-and-dispatch, not only to authored workflows (see v1 plan M6). The compose bar's "forward another agent's output" source is itself an M6 capability — there was no forward source before it. M6 delivers the whole feature at once: forwarding an already-completed turn (the snapshot case) *and* holding the send to wait on an in-flight source turn both arrive together, since both ride the same resolver.

This rule lives in Switchboard, not the harnesses, because **neither harness rejects same-session parallel invocation** — both accept it, both succeed, and the on-disk effects diverge unhelpfully (Claude Code grows an orphan branch in its session tree; Codex silently interleaves both turns into one flat transcript and a future resume cannot tell them apart). See [docs/research/same-session-parallel-invocation.md](research/same-session-parallel-invocation.md) for the probe and the empirical findings. Since the harnesses don't protect us, the dispatcher must.

Two workflows invoked simultaneously that target *disjoint* agents both run normally. The constraint is per-agent, not per-workflow.

**Out-of-band harness use is outside the enforcement layer.** If the user manually invokes `claude --resume <session-id>` or `codex exec resume <thread-id>` in a separate terminal against a session Switchboard is also tracking, the same-session-parallel-invocation hazards apply — Switchboard can't see the external process and won't gate against it. This is the trade-off for not locking users out of their own harness sessions; users who do this are taking on the risk knowingly.

### Failure handling

If a step in a workflow fails, the workflow halts. Partial results are retained. The user sees the error, can inspect the state of each agent involved, and decides whether to retry the workflow, retry from a specific step, or abandon.

A step is considered failed in any of these cases:

- An agent's turn errors (harness `is_error` / `turn.failed`).
- A pre-dispatch resolution fails: prompt ID not found in its provider, MCP server unreachable, agent referenced by name has been deleted.
- A template substitution fails (missing variable, render error).
- An agent contention refusal: the step's target is mid-turn (per §7 "Agent contention"). This counts as a step failure rather than a transient retry condition — it indicates a genuine collision with other in-flight work.
- A user manually cancels an agent's turn while the agent is participating in a workflow step. The workflow is marked **cancelled** (not failed) — the user's cancellation is intent-bearing, identical to clicking cancel-workflow directly. This rule applies uniformly: cancelling any participating agent's turn during a workflow (including just one of N agents in a fan-in step) marks the whole workflow `cancelled`.
- Within a fan-in step (Primitive 4) — or any parallel `send` — a participating agent failing marks the step failed, but Switchboard **never cancels the surviving siblings** (resolved; this supersedes the earlier "SIGTERM the survivors" rule). The policy is phased: **M6** is the non-destructive floor — survivors run to their natural terminal state, their output is retained, the step is `failed`, and retry re-runs the whole step (no partial-state-reuse semantics). **M7** layers an interactive failure-pause on top once the pause machinery (Primitive 5) exists: a sibling failure with ≥1 surviving sibling enters a workflow pause presenting the failed agent + error and each sibling's status/output, with options to retry the failed agent and continue, continue with the survivors' output only (the fan-in helpers then aggregate only the agents that succeeded), or cancel the workflow. If every agent in the step fails (no survivor) it falls back to an ordinary step failure. See `docs/workflow-spec.md` §"Sibling-failure policy" for the full rule and boundary cases.

A turn that ends with a tool **permission denial** is *not* a failure. The harness reports the denial (Claude Code's `result.permission_denials`; presumed similar in Codex but not yet verified — see §9), the model receives the denial as feedback and adapts its response, and the turn completes normally. Switchboard surfaces denials as informational ("the model attempted X, was blocked") rather than as workflow-halting errors. Failures are reserved for harness-level errors (`is_error: true` / `turn.failed` / non-zero exit), template substitution errors, and workflow-orchestration errors.

### Walking away

Workflows run inside the Switchboard backend (the Rust core; see §10 Form factor). They keep running as long as the backend process is alive — independent of whether the UI window is visible. Specifically:

- **Minimize / hide the window**: backend keeps running normally; workflow continues.
- **Close the window** (X button): hides the app to the system tray (or dock on macOS). The backend stays up; the workflow continues. The user can reopen the window from the tray icon to check on progress. On Linux desktops without tray support (per §10), Close-the-window quits the app instead of hiding to tray; user is prompted to confirm cancellation of any in-flight workflows first.
- **Quit the app explicitly** (cmd-Q, tray-menu Quit): stops the backend. If any workflows are in progress, Switchboard prompts the user to confirm and then cancels them cleanly (see "Cancelling a workflow or turn" below).
- **Machine sleep**: backend is suspended with the OS. In-flight harness calls may time out across long sleeps; on wake Switchboard surfaces any failed turns and lets the user retry. Workflows themselves don't auto-resume mid-turn.
- **Switchboard crash or OS reboot**: harness subprocesses die with Switchboard's process tree. On next start, any workflow that was in flight is surfaced (via the workflow-progress surface) as "interrupted at step N" — the last step boundary that was successfully checkpointed. For iterated workflows (Primitive 6), the checkpoint also captures the iteration index and value (e.g., "interrupted at iteration 2, step 3"). The user chooses retry-from-step-N or abandon. Mid-step recovery (resuming an interrupted in-flight turn) is out of scope; see 10.3.

When the user returns, Switchboard shows the state of any workflows that completed, are in progress, paused for user input, were cancelled, or were interrupted by a crash.

### Cancelling a workflow or turn

The user can cancel at three granularities:

- **Cancel a workflow.** Stops the workflow's orchestration. Switchboard sends `SIGTERM` to the in-flight harness subprocess (using the process group it spawned in, so single-process Claude Code and Codex's parent+child tree are both cleaned up uniformly — see §9 and the harness-cancellation research note). Partial results stay: the agent's harness session file persists on disk and can be inspected or sent further messages. The workflow is marked **cancelled** and cannot be auto-resumed — re-invoking starts from the beginning.
- **Cancel a turn.** Kills the spawned harness subprocess for a single agent's in-flight turn (useful if the agent is going off the rails). Same `SIGTERM`-to-process-group mechanism, escalating to `SIGKILL` if the process group doesn't exit promptly. The agent stays around and can be re-prompted; the harness session is in a usable state for the next message; what remains in the harness session file is whatever the harness persisted (Claude Code and Codex persist nothing for the aborted turn — it is simply absent; see §3). Because a multi-recipient send produces independent turns, cancelling one agent's turn does **not** affect its siblings — the others continue and produce their responses (outside a workflow there is no aggregation, so a cancelled turn just means that agent has no response for this send). Cancelling a turn does not clear that agent's queued messages; the next queued message dispatches when the agent goes idle. To stop everything for an agent, the user cancels the in-flight turn and removes its queued messages — two deliberate actions.
- **Cancel a send (fan-out).** A send to N recipients is presented in the unified transcript as one grouped unit (the single user message + its N responses); while any of its turns are still live, the group offers a single **cancel-send** control. Cancelling the send is **scoped to that send**, not to the agents: each recipient's turn is stopped only if the agent's *currently in-flight* turn belongs to this send (`send_id`), and any of this send's messages still *queued* behind a busy agent are removed (their text is not restored — this is an explicit stop, unlike a single queued-message removal). A recipient that already finished this send's turn and moved on to a later, unrelated turn is left untouched. Each stopped recipient becomes an independent `cancelled` outcome (identical to cancelling that turn directly); there is no aggregate "send" outcome — the grouping is a UI affordance over N independent turns. (The model has no notion of a send-level state; see "Sends and turns" above.)

Cancellation is a **distinct outcome from failure.** A cancelled turn is intent-bearing — a human (or, later, the workflow engine, or app shutdown) stopped it deliberately — not a harness error. It is surfaced and recorded as cancelled, internally tagged with its source (user / workflow / shutdown).

While the session is live, Switchboard's in-memory stream buffer holds whatever the agent produced before the kill, so the user can review that partial content in-app. That buffer is **in-memory only**; restarting Switchboard discards it. The *fact* that the turn was cancelled persists: cancelled (and failed) turns are recorded as **outcome markers** in Switchboard's conversation journal (outcome + source/reason + timestamp + agent/send, no content — see §3). On restart, history correctly shows the turn as cancelled (or failed) rather than silently omitting it, and — per §3 — any partial *content* shown after restart comes solely from the harness session file: Switchboard persists none of its own, so the post-restart partial is whatever that particular harness chose to keep (nothing, for Claude Code and Codex). This is the §3 split — Switchboard persists the user's sends and every non-completed turn's *outcome*; agent-produced *content* always comes from the harness session files, and the merge renders whatever they hold.

### Agent-directed use

Agent access (Settings → Agent MCP Server, off by default) runs an MCP server on `127.0.0.1` that an orchestrating agent calls instead of the user typing. Its tools are the operations the window performs, keyed by ids: list projects and agents, archive and unarchive projects, send to one or more agents, forward agents' latest answers, wait for a send, an agent, or a workflow run, read the conversation or one reply in pages, run and dismiss workflows, cancel. A send returns at once with an id; the orchestrator then waits in bounded calls (a minute, or up to an hour from a client that can keep a call alive) and calls again until the send is done, so no agent's work depends on a call staying open. It reads account usage windows and each agent's sidebar context figure, so an orchestrator can pick a model and effort for the quota at hand and compact an agent in time. `get_usage` refreshes Codex and Antigravity in parallel when eligible, waits up to 45 seconds, and returns the newest reading Switchboard holds for each harness. A reading or completed attempt under a minute old suppresses another read for that harness. Finished waits return the same limits as last read without starting either CLI. The report distinguishes ordinary account usage (`account`), a model reserve (`model`), and an ordinary allowance for a pool's listed models (`model_pool`). It can also fork an agent for a side question, with a message, and the fork takes its own pane in the window as the user's own forks do, with its earlier conversation.

Everything an orchestrator does goes through the same paths as the user's own actions, so the rules above hold unchanged: a busy recipient refuses or queues (the orchestrator chooses, refusing by default), outcomes are journaled, and the unified history groups each send once. Before an orchestrator's turn starts, the backend asks the window to load or refresh the project and waits for it, so the message and reply appear live, queued messages show with their cancel button, and the window's Stop controls cancel them like the user's own. The window can be closed: the app keeps running, and while agent access is on it exempts itself from App Nap. The exemption covers the app's own process; the window's page runs in the web engine's content process, which the engine may throttle while the window is hidden, so the installed app is checked with its window closed and left alone (a development build's hidden window answered after 30 minutes hidden).

What it defends against, since a send runs an agent with permission prompts disabled:

| Threat | Defended? | By |
|---|---|---|
| A web page in the user's browser reaches the server (DNS rebinding, cross-site request) | Yes | `Host` and `Origin` checks pinned to the port; a bearer token the page does not have; bound to `127.0.0.1` |
| Another user account on the same Mac | Only while the app holds the port | The bearer token, kept in the Keychain and in each client's configuration: Claude Code's and Claude Desktop's are private to the user, and Codex reads it from an environment variable the setup tells the user to keep in an owner-only file. While the app is quit or access is off, another account could listen on the port and collect the token from the next client that starts |
| Another process running as the user | No | Out of scope: such a process can already run the agent CLIs itself |
| The token committed to a repository | Yes, by setup | Settings gives only private-scope client configuration |
| A client's model loops and burns quota | Partly | Turning access off stops the server at once, though messages already queued and workflows already started keep going until the user stops them; busy recipients refuse by default, so a loop cannot pile up queued turns |
| Agents Switchboard launches get the tools | Partly, and not a security boundary | Each Claude Code and Codex run turns off any configured server named `switchboard` or at this instance's address, and each Claude Code run also one named `switchboard-chat`, the name of the Claude Desktop entry. Not covered: Antigravity agents, a Claude Code stdio bridge (`mcp-remote`) under any other name, a Codex entry in a project's `.codex/config.toml`, and a Codex entry Switchboard can't safely override (it logs a warning). This guards against a user's own configuration reaching the agents, not against an agent: an agent runs without permission prompts, so it can read the token from the user's client configuration and call the port itself. A send to a busy agent, including the caller itself, is refused by default |
| `mcp-remote` (third-party, run through `npx` for Claude Desktop) sees the token | Accepted | It runs as the user, like any client |

### Unified history after restart — worked examples

These pin how the §3 split renders concretely after an app restart, when live UI state is gone and the unified transcript is rebuilt by merging the conversation journal (user sends grouped by `send_id`; outcome markers for non-completed turns) with the harness session files (agent-produced content), ordered by timestamp. The three rendered kinds are disjoint — **user messages** come from the journal, **agent content** from harness files, **failed/cancelled markers** from the journal — so the merge never *de-dups* sources against each other. It *does* **correlate** agent content to sends: each content-bearing turn is joined to its send by a durable `hydration_key` (`TurnLink`) where one exists, positional order otherwise (see "Sends and turns" and §3). **One refinement for imported history (example 6):** for an *attached* session's turns that predate journaling — older than the agent's first journaled send — the harness file is the *only* record of the user's prompts, so those user messages are read from the harness file too. The merge stays de-dup-free because it partitions cleanly at that boundary: a turn is either journaled (user side from the journal, harness user-role copy dropped) or pre-journaling (user side from the harness file), never both. Agents below: **B** = Claude, **C** = Codex.

1. **Single completed turn.** You send "hello" to B; it completes. Journal: one `Send`, no outcome (completed turns get none). Harness file: a user-role "hello" and an assistant-role reply. **Renders:** `User → B: "hello"` (from the journal) · `B: <reply>` (harness, assistant-role only). The harness file's user-role copy is dropped — for a turn Switchboard dispatched, the journal is the canonical record of the user's words (it carries the `send_id` grouping the harness file can't). (Caveat: this drop is correct only when the journal *has* the send; see example 6 for imported history where it doesn't.)

2. **Fan-out, both complete.** One send to B and C ("status?"), both finish. Journal: two `Send` records sharing one `send_id`. Harness files: each has its own user-role "status?" + assistant reply. **Renders:** `User → B|C: "status?"` **once** (grouped by `send_id`) · `B: <reply>` · `C: <reply>`. The user message is never shown once-per-recipient.

3. **Partially-started fan-out.** You fan out "do X" to B (idle, starts) and C (busy, queued); C's queued turn is removed or the app restarts before it starts. The `Send` is written *at turn-start*, which never happened for C, so the journal has only B's record. **Renders:** `User → B: "do X"` · B's reply. **C does not appear at all** — a never-started turn has no durable existence. (You intended B *and* C, but history shows "→ B"; intended, since C never received the message.)

4. **Failed to start (no `TurnStart` ever).** You send "run build" to B; the journal write succeeds but the harness fails to launch. Journal: a `Send` plus a `Failed` outcome against the minted turn id. Harness file: nothing (the turn never ran). **Renders:** `User → B: "run build"` · `⚠ B: failed — <reason>`. Not an orphan user message with silence after it.

5. **Cancelled mid-stream.** You send "write a long essay" to B; it streams "Once upon a time…", you hit stop. *Live:* the partial text is visible from Switchboard's in-memory buffer. *After restart:* the buffer is gone, and what's shown is whatever the **harness** persisted plus the journal's `cancelled` marker. Claude Code and Codex persist nothing for an aborted turn, so it renders `User → B: "write a long essay"` · `⚠ B: cancelled` — **marker only, no partial**. A harness that *does* persist partial content renders that content above its marker automatically, with no special handling. Antigravity does since `agy` 1.5.22 (probed at 1.5.24); a real Antigravity reopen in the app has not been checked. Switchboard never persists agent content of its own; the post-restart partial is purely a function of what each harness keeps.

6. **Attached session with pre-journaling history.** You attach an existing Claude session that already has two turns — `User: "fix the build"` · `B: <reply>` — done in the `claude` CLI before Switchboard ever saw it. Then you dispatch `"now add tests"` through Switchboard; it completes. Journal: one `Send` ("now add tests"), nothing for the imported turn (it predates journaling). Harness file: both user-role prompts + both assistant replies. **Renders:** `User → B: "fix the build"` · `B: <reply>` · `User → B: "now add tests"` · `B: <reply>`. The imported prompt comes from the **harness file** (the journal never saw it); the dispatched prompt comes from the **journal** (and its harness user-role copy is dropped, per example 1). The boundary is the agent's first journaled send: turns before it take their user side from the harness file, turns at/after it from the journal — so nothing is dropped and nothing is doubled. *(Attaching loads the session through this same merge, so the view at attach time and after a restart agree. Without the boundary, the imported prompt would vanish, leaving an orphaned reply. The merge reads the leading, un-journaled turns' prompts from the harness file. Correlation is a **durable key-join first, positional fallback**: a content-bearing turn with a `TurnLink` is matched to its send by `hydration_key` (and its harness-echoed prompt suppressed via the same reply/provenance pairing), so a stray record can't shift a different send's grouping; only the residual — keyless/legacy/in-flight turns — is decided positionally, which for Claude means the session file's provenance marker (`promptSource`, immune to interleaved `/compact` housekeeping and bare-CLI prompts) with order-alignment as the final fallback when no marker is present.)*

In a fan-out where outcomes differ per recipient (e.g. B completes, C is cancelled — whether individually or via cancel-send), these compose: the user message renders once (`User → B|C`), then B's completed content, then C's `cancelled` marker (with C's partial above it only if C's harness persisted any), interleaved by timestamp. Cancellation/error is always per-turn; there is no aggregate send-level outcome record.

## 8. Worked example: review-and-recommend

To anchor the abstractions above, here is what a code-review workflow looks like end to end.

**Setup:**

The user has a project `feature-event-logs` open in Switchboard. They have three agents:

- `implementer` (Claude Code)
- `reviewer-claude` (Claude Code)
- `reviewer-codex` (Codex)

All three are listed in the overview sidebar. The unified project transcript shows their conversation history so far in chronological order.

The user has authored a workflow in their user-global workflows folder (the OS config dir's `workflows/`, e.g. `~/Library/Application Support/switchboard/workflows/review-analyze.yaml`) — a variant of the built-in that hands the aggregated reviews to a saved cross-platform analysis prompt instead of an inline `text` step. Both prompts are **hardcoded** in the workflow file: the reviewers run `builtin:code-review`, and the analysis step runs the prompt the user keeps in Tiddly (`tiddly:ai-review-feedback`), with the aggregated reviews wired into its `review` argument via a computed `template_vars` binding. Both resolve because Switchboard routes each ID to its named provider — which is the point of the example.

**Invocation:**

1. The user invokes the workflow: "Run review-and-recommend."
2. Switchboard pops up an invocation form with one field per declared input plus the auto-derived user-fillable arguments of the workflow's hardcoded prompts (`primary_agent`, `reviewer_agents`, and `code-review`'s optional `context` — see §4 for the schema). The user fills in:
   - **`primary_agent`** → `implementer`
   - **`reviewer_agents`** → `reviewer-claude` and `reviewer-codex` (multi-select)
   - **`context`** (auto-derived from `builtin:code-review`) → "Review milestone 1, focus on the event-emission API."

   The prompts themselves (`builtin:code-review` for the reviewers, `tiddly:ai-review-feedback` for the analysis) are hardcoded in the workflow, so there is no prompt-picker field; and `ai-review-feedback`'s `review` argument is a computed binding (the aggregated reviews), so it is not shown to the user.
3. The user confirms. The workflow launches.

**Execution:**

1. Switchboard sends the review-prompt message (with user context appended) to both reviewers in parallel. Each reviewer runs.
2. Switchboard waits for both reviewers to complete their turns.
3. Switchboard collects both reviewers' final responses.
4. Switchboard composes the two reviews into a single aggregated text blob (canonical shape per `docs/workflow-spec.md`), then renders the hardcoded analysis prompt (`tiddly:ai-review-feedback`) with that blob bound to the prompt's `review` argument via the workflow's computed `template_vars`. Because the analysis prompt is a generic Tiddly prompt that takes a single text argument, no Switchboard-specific authoring is needed — the helper does the formatting.
5. Switchboard sends the rendered message to `implementer` (the agent supplied as the workflow's `primary_agent` input).
6. The implementer runs and produces its response.
7. Workflow complete. The user is notified.

**During execution:**

Each reviewer's turn appears in the unified project transcript as it streams — attributed to `reviewer-claude` and `reviewer-codex` respectively — so the user reads both reviews interleaved chronologically as they land. The overview sidebar shows real-time status (running → completed) and per-agent cost / quota for each reviewer. When the implementer kicks in, its aggregated turn appears next in the same transcript, attributed to `implementer`. The workflow-progress surface (per §7) shows where the workflow is overall — e.g., "review-and-recommend: step 2 of 3 (waiting on reviewers)" — alongside the transcript and sidebar.

**Afterwards:**

The user reads the implementer's response and decides what's next. Common follow-ups: compose-and-dispatch the response onward (e.g., forward to a follow-up agent with a wrapping prompt — see §7 "Composing and dispatching messages"), invoke another workflow, or just stop. The workflow is done; the next move is the user's.

**Variation worth noting:** the same workflow could insert a Primitive 5 (Pause for user input) step between the aggregation and the implementer dispatch — letting the user read the aggregated reviews and weigh in (approve, redirect, add context) before the implementer runs. The workflow then dispatches the user's input together with the aggregation to the implementer. This is the natural shape when you want the autonomous fan-out-and-aggregate work to happen without you, but reserve the judgment moment for yourself.

## 9. Harness integration

Switchboard interacts with Claude Code and Codex through their non-interactive modes (`claude -p`, `codex exec`). The underlying sessions are real harness sessions backed by each harness's own session files — they survive Switchboard, can be resumed later, and could in principle be opened in the harness's interactive TUI by the user if they wanted. Switchboard does not lock the user out of the harness; it just drives it.

The architectural backbone of this section is the **per-harness adapter** pattern (design-pattern sense): one adapter per harness translates that harness's native event stream into a normalized internal stream the rest of Switchboard consumes. This keeps the workflow engine, UI, and persistence layer harness-agnostic, while letting each adapter handle its own quirks (event vocabularies, exit-code semantics, session-file richness, etc.). See "Per-harness adapter and normalized event stream" below for the shape. Per-harness ground truth lives in [harness-behavior.md](harness-behavior.md) (raw probes archived under `research/archive/`).

### Process model

Per-message process spawn for v1: each turn invokes the harness's non-interactive mode — passing the prior turn's session id via that harness's own resume/continuation flag — captures the output, and exits. State persists in the harness's session files between invocations, so a resumed turn restores prior context without Switchboard replaying it. (The exact per-harness flags and argument shapes are an adapter implementation detail — they differ per CLI and shift across CLI versions — so they live in the harness adapters and [harness-behavior.md](harness-behavior.md), not here.) Long-lived agent processes can be considered later if latency matters.

**Antigravity is the structural outlier.** `agy` is a thin client to a server-side agent with a contract unlike the other two: a **control-only** structured stream (`--output-format stream-json`, added agy 1.1.8) — it carries the terminal verdict and tool-failure signals but no thinking text, and stdout's plain-markdown drip can't be used for content because it replays prior answers on resume, so the adapter tails `transcript.jsonl` for all content; the conversation UUID is **server-assigned**, captured from the control stream's `init` event (**primary** since agy 1.1.8), falling back to the per-dispatch CLI log and then to watching for a new `~/.gemini/antigravity-cli/brain/<uuid>/` directory — the fallbacks are retained because only the last of them is prompt-correlated, which is what keeps concurrent same-cwd dispatches from binding each other's conversation. Persisted to the agent's registry record (`AgentRecord.session_locator`) via a normalized capture event the dispatcher writes — first capture, or, with `agy` before 1.5.20, a fork-and-heal when the resumed conversation no longer existed (1.5.20 and later refuse that resume, and the turn fails); resume passes the captured UUID via `--conversation`; and the process exit — not a stream/transcript record — remains the authoritative turn terminator. Exit behavior varies by failure shape in the 1.1.x line (a timeout or empty prompt exits 1; a prompt that is exactly a flag token exits 2), but outcome classification stays **signal-based** and never gates on exit status: the full map is unprobed, and the stream plus stderr signals are sufficient. Auth is macOS-Keychain-only, and a stale token triggers an interactive-OAuth fallback the adapter detects on **stderr** (where agy 1.1.x moved its diagnostics) and force-kills. Full ground truth in [harness-behavior.md](harness-behavior.md).

**Why Antigravity roots under `~/.gemini/`.** `agy` shares Google's config root even though it is a distinct product. Switchboard also shipped a **Gemini CLI adapter until 2026-08-27**, when it was removed: Google withdrew Gemini CLI access for individual accounts (Antigravity is its replacement for those tiers), which made the adapter impossible to exercise in live tests or by hand. See `harness-behavior.md` G26 and the removal milestone in `docs/implementation_plans/2026-08-27-cross-project-operations-and-central-store.md`.

Switchboard runs `claude -p` in its **default** mode (no `--bare`) so the agent inherits the user's full environment: skills, hooks, plugins, MCP servers, CLAUDE.md, and auto-memory all load exactly as they would in an interactive session, except Switchboard's own MCP server, which Switchboard turns off for each Claude Code and Codex run apart from the entries it can't catch ([harness-behavior.md](harness-behavior.md) §3.13). The Codex equivalent (we do not pass `--ignore-user-config` or `--ephemeral`) gives the same outcome: the user's `~/.codex/config.toml` and session persistence are honored. Switchboard also passes `--trust` to Codex 0.169.0 and newer, which marks the folder trusted in that file, so a project's `.codex/config.toml` loads as it does in an interactive session in a trusted folder; it leaves the flag off in a folder the user marked untrusted, and when that file can't be written ([harness-behavior.md](harness-behavior.md) §3.14). This is deliberate — Switchboard's value is to orchestrate normal Claude Code / Codex sessions, not to amputate them. Anthropic has stated that `--bare` will become the `-p` default in a future release; when that happens, Switchboard will need to pass equivalent context-loading flags (`--mcp-config`, `--agents`, `--plugin-dir`, `--settings`, `--append-system-prompt`) to preserve current behavior. To make that change a one-place edit, harness command-line construction is centralized in a single "harness invoker" helper from day one. Tracked under open question 10.9; full background in [docs/research/archive/claude-code-headless.md](research/archive/claude-code-headless.md).

Switchboard consumes the harness stream by spawning the process, reading stdout line-by-line as JSONL, and dispatching each event into the normalized event stream described below. Standard pipe-and-readline; no file-watching for the basic case. Per-harness stream details live in the per-harness observed-behavior docs under `docs/research/`.

**Process group**: the harness is spawned in its own process group (Rust: `Command::process_group(0)`) so cancellation can `killpg` the entire group with one signal. This handles both Claude Code (single process) and Codex (Node parent + Rust child) uniformly — verified empirically; see the cancellation sections of the per-harness research notes. **Note**: Codex's parent process catches `SIGTERM` and exits with code `0`, so Switchboard cannot detect cancellation from the exit code alone — it relies on the absence of a terminal event in the stream (`turn.completed` or `turn.failed`).

**Per-harness flag baselines** for scope-gatekeeping checks that the harness imposes by default:

- **Codex** passes `--skip-git-repo-check` unconditionally. Switchboard's safety guidance about git-tracked projects (see §9 "Safety guidance") sits at a higher layer than Codex's own check; we don't want Codex refusing to spawn in a non-git directory just because the user hasn't initialized a repo yet.
- **Antigravity** passes `--dangerously-skip-permissions` unconditionally. Without it, tool calls would block on interactive permission prompts that a headless dispatch can't answer. The bound cwd is the user's own workspace, so per-tool approval is auto-granted, consistent with the max-autonomy posture (§11).
- **Claude** passes `--chrome` or `--no-chrome` on every dispatch, from the user-global `claude_chrome_enabled` preference. Stated in both directions so Claude Code's own persisted `claudeInChromeDefaultEnabled` cannot leave an agent holding browser tools while Switchboard's Settings reads off; both flags have existed since 2.0.72, so this imposes no practical CLI floor.

**Browser control** is the one capability where the harnesses diverge on *who can enable it*, rather than on how it behaves:

| Harness | Enabled by | Switchboard can drive it |
|---|---|---|
| **Claude Code** | `--chrome` / `--no-chrome`, per invocation | ✅ user-global preference, sampled per turn |
| **Codex** | `[plugins."chrome@openai-bundled"]` in `~/.codex/config.toml`, written by the ChatGPT desktop app | ❌ global config Switchboard does not own; `codex exec` inherits it |
| **Antigravity** | not probed | — |

Claude's browser tools arrive as a built-in MCP server (`claude-in-chrome`) reported in `SessionMeta.mcp_servers`, so they surface per agent with no new UI. Operational detail — including that a missing extension fails invisibly to a supervising process — is in [harness-behavior.md](harness-behavior.md) §3.8.

### Permissions and sandboxing

For v1, Switchboard runs all three harnesses with maximum autonomy — skip-permissions is effectively required, not optional:

- Claude Code: `--dangerously-skip-permissions`
- Codex: `--dangerously-bypass-approvals-and-sandbox` (also accepts `--yolo` as an undocumented alias in 0.128.0; relying on the long form is safer)
- Antigravity: `--dangerously-skip-permissions`

This is a deliberate v1 simplification. Headless mode has no native interactive permission prompt UX, and building one inside Switchboard (intercept denials at runtime, modal-prompt the user, re-issue the turn) is non-trivial work that we don't want to gate v1 on. Granular permission control is a deferred design decision — see §11.

**Known issues to track:**

- Codex has open bugs around `--dangerously-bypass-approvals-and-sandbox` not fully bypassing in all sub-modes (e.g., a recent regression where the directory-trust prompt fires anyway). Switchboard should pin tested Codex versions and surface any unexpected prompts as errors.
- Codex separates approval policy from sandbox mode. The MVP collapses these; v2 may expose them separately.

### Safety guidance

Switchboard's v1 posture (autonomous agents with full filesystem and shell access, workflows that can run unattended) makes git-based projects strongly recommended: uncommitted local damage is recoverable; surprise rewrites of untracked files are not. Concrete guidance:

- Run workflows inside a project that's checked into git.
- Commit work in progress before invoking long-running workflows.
- Treat unattended runs as risky-by-default.

A one-time first-launch acknowledgement dialog (with a checkbox the user must tick to proceed) surfaces this posture explicitly so users opt in knowingly rather than discovering the autonomy posture after damage. This is a v1 acceptance item.

**Why not a more constrained default?** We considered shipping with `--sandbox workspace-write` (Codex) and an equivalent constrained `--permission-mode` for Claude Code. Both block network access and out-of-cwd shell writes, which would silently break the agent capabilities Switchboard exists to coordinate: a reviewer using `gh pr view`, an implementer running `cargo build` against a new dependency, any agent calling an external API or running a tool that fetches data. The choice would make the safe default the *broken* default, training users to bypass the safety guard reflexively — worst of both worlds. Full autonomy is the default that makes the headline workflows actually run. Granular permission control (allowlists, per-agent constraints, per-workflow scoping) is tracked in §11 for users who want a more restrictive posture later.

### Harness capabilities Switchboard depends on

The capabilities and behaviors Switchboard needs from each harness, with notes on what is exposed natively, derived, or unavailable. Hands-on probe results are distilled in [harness-behavior.md](harness-behavior.md) (raw captures under `research/archive/`).

| Capability | Claude Code | Codex | Antigravity |
|---|---|---|---|
| Spawn with explicit flags | native | native | native |
| Send + capture structured stream | native | native | **control-channel only** (`--output-format stream-json`, added agy 1.1.8): its `result` event is the terminal verdict and its `state:"ERROR"` tool steps report a rejected tool call (since agy 1.4.2 the transcript records one too, G49), but it carries **no thinking text**, so all displayed content is still tailed from `transcript.jsonl` |
| Detect turn completion | native | native | derived (process exit remains the authoritative terminator; the stream's `result` supplies the verdict) |
| Detect errors | native | native (asymmetric payload) | derived (stream `result.error` + the stderr `Error:` line; per-dispatch CLI-log scan as fallback) |
| Resume by UUID | native | native | native (`--conversation <uuid>`) |
| Select model per agent | native (`--model`) | native (`-m`) | native (`--model <slug>`, per invocation; mutates no harness-owned config) |
| Select reasoning effort per agent | native (`--effort`) | native (`-c model_reasoning_effort=`) | native (`--effort`, **paired with `--model`**; valid levels are per-model, and mandatory for models that have the axis) |
| Assign session ID at spawn | native (`--session-id`) | unavailable (captured from stream → registry record) | unavailable (server-assigned; captured from `brain/<uuid>/` → registry record) |
| Fork from checkpoint | native (`--resume` + `--session-id` + `--fork-session`) | headless via `codex exec fork` since 0.148.0 (probed 2026-10-11 @ 0.162.1); wired: a promptless fork, then an ordinary first turn | unavailable |
| Read context window in stream | native (`result.modelUsage`) | unavailable (session-file only) | no context window anywhere (server-side); token counts *are* on the stream's `result.usage` but are deliberately unconsumed — with no window they cannot drive the context bar |
| Read cost in stream | native (`total_cost_usd`) | unavailable (subscription quota model) | unavailable (server-side) |
| Read rate-limit / quota | native (`rate_limit_event.unifiedWindows` on the stream — **undocumented**, found by probe, guarded by a live test) | native (`account/rateLimits/read` over `codex app-server` — an on-demand account query, **undocumented**, guarded by a live test) | on demand through MCP (`agy usage --json`, outside any turn and guarded by a live test, [Harness behavior](harness-behavior.md) §3) |
| Tool calls + results in stream | native (typed blocks) | native (`command_execution` only) | derived (calls and results from the `transcript.jsonl` tail; tool **failures** only from the control stream — the one shape disk never records) |
| Manual compaction | native (`-p "/compact"` on a resumed session; the CLI intercepts it locally) | headless via `codex app-server` `thread/compact/start` only (2026-09-16 probe); wired through a short-lived app-server per compaction, because `codex exec` cannot compact at all | unavailable (built upstream, behind the remote feature flag `enable-compact-slash-command`) |
| Context breakdown | native (`-p "/context"` on a resumed session; intercepted locally, answers with a structured object, costs nothing) | unavailable — answered by the *model* from inference, which is worse than absent | unavailable (print mode refuses `/context`; exit 2) |
| Capture permission denials | native (`result.permission_denials`) | presumed (verification deferred) | n/a (auto-approved via `--dangerously-skip-permissions`) |
| Run agents concurrently | confirmed | presumed | confirmed (distinct server-assigned UUIDs; no prefix-collision hazard) |
| Durable send↔turn correlation | native for ordinary turns (key-join on first assistant `message.id`); imported/local-command compatibility output is positional | native (key-join on `turn_context.turn_id` via enrichment; probe-verified) | **positional only** (no per-turn id — order/count fallback; G24) |

**Per-row notes** (only where the matrix needs elaboration):

- **Send + capture structured stream**: Claude and Codex each emit a structured JSON event stream in their non-interactive modes (the adapter requests it per CLI — illustratively `--output-format stream-json` / `--json`). **Antigravity's structured stream is control-only** — `agy` gained `--output-format stream-json` at 1.1.8 and the adapter requests it on every dispatch, but it carries no thinking text, so it supplies the terminal verdict and the tool-failure signal while **all displayed content** still comes from the `transcript.jsonl` tail (stdout's markdown drip is unusable — it replays prior answers on resume); see "Antigravity is the first adapter that builds its live stream from a file tail" above.
- **Detect turn completion**: single terminal event per turn for the two structured-stream harnesses. Claude: `result`. Codex: `turn.completed` (success) or `turn.failed` (error). The adapter waits for whichever terminal shape the harness emits. **Antigravity is the exception** — its control stream's `result` event supplies the terminal *verdict*, but **process exit** remains the turn *terminator* (see Process model). The two are deliberately distinct: the verdict says how the turn went, the exit says when it is over.
- **Detect errors**: Claude uses `result.is_error` and/or `result.api_error_status` (do **not** rely on `result.subtype` — stays `"success"` even on error). Codex: `turn.failed` event terminates the turn with the API error in the payload. Both exit non-zero on error. **Antigravity is the exception** — its verdict comes from the control stream's `result` event, backed by the stderr `Error:` / `Authentication required` lines (agy 1.1.x moved diagnostics off stdout) and a per-dispatch CLI-log scan as fallback. Exit behavior varies by failure shape rather than being uniformly 0, but the adapter deliberately never gates outcome on exit status — the full map is unprobed and the signals above are sufficient.
- **Assign session ID at spawn**: Claude lets the caller pass `--session-id <uuid>`. Codex and Antigravity assign their own server-side and Switchboard captures it (Codex from the first stream event; Antigravity from its stream `init` event, with the CLI log and `brain/<uuid>/` directory as fallbacks) — both persist the captured locator to the agent's registry record (`session_locator`) via a normalized capture event the dispatcher writes.
- **Select model / reasoning effort per agent**: model and effort are two independent per-agent axes with different per-harness capability sets (`HarnessKind::supports_model_selection` / `supports_effort_selection`; full ground truth in [harness-behavior.md](harness-behavior.md) §3.3/§3.4). Each axis has an ordered quick-choice set and one current value; Settings owns the equivalent per-harness sets and independent defaults used by Add Agent and new-project auto-seeding. Creation resolves those defaults into a dispatch-ready current pair without changing either choice set. The shared editor uses multi-select toggles plus an explicit default/current selector only when needed. In the sidebar, one choice is metadata, two choices switch in one click, and three or more use a menu. Changing one axis preserves the other whenever the resulting pair is valid, and the complete selection is persisted atomically. The current pair is captured per send and both values are sent on every turn when set (idempotent for Claude, required per-invocation for Codex/Antigravity). **Both axes are drivable on all three harnesses.** (Antigravity was the holdout until agy 1.1.19 made both per-invocation flags; the former lever, its global settings file, is harness-owned and remains untouched.) Antigravity is also the only harness where effort is **model-dependent and sometimes mandatory** — `HarnessKind::effort_requires_model` — so incompatible quick switches are disabled and model changes resolve to a compatible configured effort. Per-turn model is recorded on the transcript for all model-reporting harnesses. Codex, Claude and Antigravity also record per-turn effort. Antigravity takes both from the turn's last usable `PLANNER_RESPONSE.model`, falling back to the carried settings announcement when the turn has no usable reply model.
- **Fork from checkpoint**: Claude `--fork-session` with `--resume`, plus `--session-id` to choose the forked session's id — so Switchboard pre-generates the fork's locator at registration, same as a fresh Claude agent (2026-08-10 re-probe; previously assumed to require capturing the id from `system/init`). Codex: `codex exec fork <SESSION_ID> [PROMPT]` forks headlessly through the same `codex exec` transport our turns use (added in 0.148.0, probed 2026-10-11), and the experimental `codex app-server` also exposes `thread/fork` (found 2026-08-10, unused). Switchboard uses the promptless form: create the fork, then send the message as its first ordinary turn (§7). Antigravity has no equivalent. The Fork affordance (the send button's second half) is offered on Claude Code and Codex agents and hidden for Antigravity; the `⇧⌘↵` shortcut stays live and refuses with the reason, so the explanation survives the control being hidden. Full mechanics in [harness-behavior.md](harness-behavior.md) §3.5.
- **Read context window in stream**: Claude is the only harness with this stream-side. Codex enriches from the session file's `task_started.model_context_window` per resolved 10.15. Antigravity exposes no **context window** anywhere (server-side), so its bar is hidden too — though it does report raw token counts on the control stream's `result.usage`, which the adapter deliberately leaves unconsumed: without a window they cannot drive the bar (per the per-harness sidebar matrix in §7).
- **Read cost in stream**: Claude only (Agent SDK credit pool post-2026-06-15). Codex doesn't expose dollar costs under subscription auth; Antigravity surfaces no cost data at all.
- **Read rate-limit / quota**: Claude reports limits on the turn stream. Codex and Antigravity have separate account commands. **Codex is asked rather than reported to**: `account/rateLimits/read` over `codex app-server` returns every metered quota keyed by `limit_id`, outside any turn, costing no quota and answering while the account is capped (class E). It replaced a session-file read that could only ever carry one quota of N without saying which. Claude emits one on the stream carrying a `unifiedWindows` map — every key becomes its own meter — plus a second event when a window passes its warning threshold; that payload is stream-only, so it is persisted to the metadata sidecar and shown with a snapshot age after a restart. **Neither field is documented by its vendor**, and Claude's was found only by probing, so `live_claude_rate_limit_carries_unified_windows` exists to notice if it moves. MCP's `get_usage` reads Antigravity's model-pool limits through `agy usage --json` outside any turn. Antigravity does not emit a quota event during a turn or render a sidebar meter. See [Harness behavior](harness-behavior.md) §3.
- **Context breakdown**: Claude only. The CLI intercepts `/context` locally and answers with both a structured `context_usage` object and the printed table, at no model cost, which is what makes the panel a measurement rather than a scrape. On Codex the same command is answered by the model from inference — a fabricated breakdown whose every number reads like a fact — so the capability predicate refuses rather than asks. Antigravity is excluded for the plainer reason that its print mode has no `/context` to call (§5.1); what its *model* would do with the string is untested, because Switchboard passes `--disable-slash-commands` on every Antigravity dispatch. Full protocol, the disk-parser routing, and why terminal-run reports stay uncaptured are in [harness-behavior.md](harness-behavior.md) §3.11.
- **Tool calls + results in stream**: structurally divergent across harnesses. Claude emits typed `tool_use` / `tool_result` content blocks with named tools (including MCP). Codex routes everything through `command_execution` items (raw shell commands with `aggregated_output` and `exit_code`). Antigravity recovers tool calls and results from the `transcript.jsonl` tail (`PLANNER_RESPONSE.tool_calls` → `ToolStarted`; the matching tool-result record → `ToolCompleted`), paired by **exact expected step** — `result_step = planner_step + 1 + call_index`, never arrival order. Its control stream carries one tool event and only one: a `state:"ERROR"` step for a call agy rejected. At agy 1.1.19 that was the sole witness, because the transcript recorded nothing (G32); at 1.4.2 the transcript records the failure as a `status:"ERROR"` result, which settles the step, and the stream's report is used only for a call that leaves no record (G49). Switchboard renders these differently per harness; no single unified rendering. **No raw token counts are surfaced in the UI for any harness** — tokens are plumbed through the event stream and used internally (context utilization, debugging), but the user-facing surface is dollars (Claude) or quota (Codex) or empty (Antigravity).
- **Permission denials**: Claude's `result.permission_denials` is informational (not a turn-error); the model receives them as feedback and adapts. Codex behavior is presumed similar but unverified — §7 wording is hedged accordingly. Antigravity runs with `--dangerously-skip-permissions`, so tool calls are auto-approved and no denial signal is produced.
- **Run agents concurrently**: Claude confirmed via three parallel `claude -p` invocations producing three independent session files. Codex's process model and per-session-file isolation suggest the property holds; explicit verification deferred. Antigravity gets a distinct server-assigned UUID per conversation (no filename-prefix collision hazard), and the adapter correlates each dispatch to its conversation by exact prompt match — so byte-identical concurrent prompts in one cwd fail loud rather than mis-bind. Concurrent starts have one upstream hazard: `agy` can then load every MCP tool eagerly, and a `null` enum member in a tool schema fails a Gemini-model turn with a 400 ([harness-behavior.md](harness-behavior.md) §7.4).

### Per-harness adapter and normalized event stream

The three harness streams (Claude Code, Codex, Antigravity) are structurally different (event-name vocabularies, content shapes, where context-window / rate-limit / cost info appears, what's in the session file vs. stream-only). To keep the rest of Switchboard harness-agnostic, the harness layer is organized around **per-harness adapters** that translate native events into a normalized internal event stream the rest of the system consumes.

Each adapter is responsible for: building the harness command line, spawning the process, parsing its native stream, normalizing into the event vocabulary below, and surfacing harness-specific metadata in `raw` so callers that need to dig in can. The workflow engine, UI, and persistence layer consume only the normalized stream.

**Antigravity is the first adapter that builds its live stream from a file tail, not stdout.** Claude and Codex parse a single structured JSONL stream from stdout. Antigravity's structured stream is a control channel that carries no thinking text, so its adapter tails the conversation's `transcript.jsonl` for **all** displayed content — assistant text (`ContentChunk { Text }`), `thinking` (`ContentChunk { Thinking }`), and tool lifecycle (`ToolStarted` / `ToolCompleted`) — which is the same source hydration reconstructs from on project reopen. **stdout is a control channel, not a content source**: `agy` replays the whole conversation's prior answers to stdout on a resume turn (so emitting it would make each turn accumulate every earlier answer), and the adapter reads it only for the auth-failure fast-fail, `Error:` lines, and a "produced output" liveness signal (used to distinguish output-without-a-readable-answer from no-output — not a success signal; a turn completes only on a transcript terminal answer). The cost of transcript-sourcing is that the answer lands when its record is written (turn completion) rather than char-streaming; thinking and tools still stream live as their records arrive. See [harness-behavior.md](harness-behavior.md).

#### Event vocabulary

The authoritative struct definitions live in [`crates/harness/src/events.rs`](../crates/harness/src/events.rs). The summary here is for design-doc readers who need a one-line orientation per event without opening the code.

| Event | Purpose |
|---|---|
| `SessionMeta { agent, model, harness_version, tools, mcp_servers, skills, raw }` | Emitted once at first turn. Carries session-scope metadata for the sidebar. Per-field sources differ by harness — see table below. |
| `TurnStart { agent, session_id }` | A turn has begun. The UI uses this to lock the compose bar for the affected agent and start the busy indicator. |
| `ContentChunk { agent, kind: thinking \| text, data }` | A piece of model output. The `kind` discriminator lets the UI render reasoning blocks separately from final response text. |
| `ToolStarted { agent, tool_use_id, kind, input }` | A tool call was dispatched. Fires *before* the result lands so the UI can show "running tool... (3.2s elapsed)" rather than appearing frozen. |
| `ToolCompleted { agent, tool_use_id, output, is_error }` | The tool returned. Paired with its `ToolStarted` via `tool_use_id`. |
| `TurnEnd { agent, outcome, ended_at, usage? }` | Terminal event. Exactly one per turn. `usage` carries token counts and (where available) `context_window` / `total_cost_usd`. See *Terminal outcome variants* below. |
| `RateLimitEvent { agent, info }` | Harness-specific quota signal, surfaced for UI display. The workflow engine doesn't interpret it. **Claude** emits it on the live stream with no session-file equivalent (class C) — so it's persisted to the per-agent metadata sidecar (`<agent-id>.meta.json`) to survive restart. **Codex no longer emits it at all** — its quota comes from the account query (class E), which is not a turn event and reaches the frontend through its own command. An internal `RateLimitSource` discriminator (`StreamOnly` vs `SessionFileBacked`) decides persistence and is **dropped at the wire boundary** — the frontend doesn't see it; `SessionFileBacked` has no production producer since Codex's quota moved. Antigravity emits no rate-limit signal. |

#### Terminal outcome variants

`TurnEnd.outcome` is the discriminator that distinguishes success from each failure class:

- **`Completed`** — harness reported a clean terminal event.
- **`Failed { kind: HarnessError, message }`** — harness's terminal event reported `is_error`. Causes: bad model name, rate limit, transient API error, invalid prompt content. The harness gave us a clean error signal.
- **`Failed { kind: AdapterFailure, message }`** — synthesized by the adapter. Causes: subprocess died, parser hit malformed JSON, or stdout EOF arrived without a terminal event (e.g., Codex parent silently exits 0 on SIGTERM). Infrastructure-level; not the user's fault.
- **`Failed { kind: AuthFailure, message }`** — auth is missing or expired. Detected per-harness: Claude `assistant.error == "authentication_failed"`; Codex `turn.failed.error.message` contains `"401 Unauthorized"`; Antigravity's `Authentication required` / `authentication timed out` lines, matched on **stderr** (where agy 1.1.x moved its diagnostics) with the stdout scan retained as a backstop. The exact 1.1.x auth shape is **unverified** — probing it requires logging the developer out — so both streams stay wired. Each adapter **authors** an actionable message (names the harness + recovery command, e.g. `claude auth login` / `codex login`); the transcript renders it like any other failed turn. There is **no auth banner** — auth is reactive-only (§37). The `kind` is retained on the wire for future retry-policy decisions, not a per-kind render.
- **`Cancelled { source: User | Workflow }`** — reserved for M4 when per-turn cancellation lands.

**Why a single terminal event type.** Terminal status lives in `outcome` — there is no separate `TurnAborted` / `TurnTimeout` / `TurnCancelled` wire event. The `kind` field on `Failed` lets consumers (UI, partial-failure rules) distinguish causes without proliferating variants at the event level. Exactly one `TurnEnd` per turn, always.

#### SessionMeta per-harness sources

For each `SessionMeta` field, where each harness sources the value live (from the stream) and on rehydration (parsing the session file plus any Switchboard-side fallback). Empty cells mean Switchboard returns the field's default (empty string or empty vec) for that harness on that path.

| Field | Claude (live) | Claude (rehydration) | Codex (live + rehydration) | Antigravity (live + rehydration) |
|---|---|---|---|---|
| `model` | `system/init` stream event | session-file `system/init` record | session-file first `turn_context` record | Live: the effective model sent in `TurnEnd.model`. Rehydration: the first `USER_INPUT` settings announcement, if present. Reopened turn footers use each turn's effective model, not the session summary. |
| `harness_version` | `system/init.claude_code_version` | session-file `system/init` | session-file `session_meta.cli_version` | live: lazy `agy --version` (cached `OnceLock`); rehydration: empty |
| `mcp_servers` | `system/init.mcp_servers` (Claude pre-merges scopes) | Switchboard reads `~/.claude.json` (user + local) + `<cwd>/.mcp.json` (project) | Switchboard reads `~/.codex/config.toml` + `<cwd>/.codex/config.toml` | Switchboard reads `~/.gemini/config/mcp_config.json` (user scope only) |
| `skills` | `system/init.skills` (Claude pre-merges scopes) | Switchboard directory-scans `~/.claude/skills/` + `<cwd>/.claude/skills/` | Switchboard directory-scans `~/.agents/skills/` + `<cwd>/.agents/skills/` | Switchboard scans `~/.agents/skills/`, `~/.gemini/config/skills/`, `~/.gemini/skills/`, `~/.gemini/antigravity-cli/skills/` and `<cwd>/.agents/skills/` for standalone folder names. Skills under `~/.gemini/config/plugins/` keep the `<plugin>/<skill>` name. |
| `tools` | `system/init.tools` (merged builtin + MCP + dynamic list) | empty | empty | empty |

**Cross-harness invariants** that apply to both `mcp_servers` and `skills`:

- **Project / workspace scope wins where Switchboard merges records by name.** Antigravity's skill scan only merges names, so it lists a standalone name once without choosing which file Antigravity loads.
- **Codex and Antigravity share `~/.agents/skills/` for user-scope discovery.** Both also scan `<cwd>/.agents/skills/` for project skills.
- **Display-only.** Registry loader errors do not fail dispatch. The Antigravity skills loader skips a missing folder silently. An unreadable folder logs a warning and contributes no skills. The loader still scans the other folders.

The `tools` field is preserved across the wire for the populated Claude-live path; it's reserved for a future symmetric registry surface across harnesses (Codex has no `init`-event tools list to draw from).

#### Notes

- **Codex session-file dependency.** Reading Codex session files in addition to the `--json` stream is a committed v1 dependency for the Codex adapter (per resolved 10.15) — needed to fill in gaps the stream doesn't expose (`model_context_window`, full reasoning blocks, `session_meta`). Multiple §7 and §9 commitments depend on this enrichment.
- **Forward-compat — §7 workflow status taxonomy.** §7 describes workflow-level status as "complete, cancelled, failed, interrupted." After M4 lands `Cancelled` as a top-level `TurnOutcome` variant, the per-turn vocabulary will be `Completed | Failed | Cancelled` — three statuses, not four. Where does "interrupted" map? Two reasonable resolutions for when M4 expansion picks this up: (a) fold into `Cancelled { source: User | Workflow | Signal }`, with `Signal` covering SIGINT/SIGTERM (cleanest — one variant, source field discriminates); (b) keep `Interrupted` as its own top-level `TurnOutcome` variant for OS-signal-driven shutdowns specifically. Decision deferred to M4, but flagged here so §7 and §9 don't silently drift in the meantime.

### Claude slash-leading messages

For a Claude agent, the ordinary composer has one invariant: a send is model input, not an implicit harness command. Typing `/` into an empty composer opens Switchboard's prompt picker; an unmatched query can be inserted back into the message. At dispatch, Claude receives a transport-only leading ASCII space for any prompt whose first character is `/`, bypassing Claude Code's local command parser while the journal and transcript retain the user's exact text. Other harnesses receive the text unchanged and retain their native headless semantics.

Claude-local commands (`/model`, `/clear`, `/plugin`, user-invoked skills, custom commands, and MCP prompts) are not invoked through ordinary sends. If Switchboard adds them later, they require an explicit command action whose semantics and headless availability are visible before execution. Auto-invoked skills remain unaffected (see §6).

### What we lose by going non-interactive

The interactive Claude Code, Codex, and Antigravity TUIs are not used. Switchboard renders the output itself. This means rendering tool calls, diffs, todo lists, and thinking blocks is Switchboard's responsibility.

What is **preserved** because the harness still runs in default mode: hooks fire, MCP servers connect and tools work, auto-invoked skills trigger normally, sub-agents (Claude Code's `Agent` tool, Antigravity's `invoke_subagent`) spawn as expected, auto-compaction runs when context climbs. Cross-harness, a sub-agent invocation surfaces in Switchboard as **a single tool call from the parent's view** (one `ToolStarted` + one `ToolCompleted` for the delegation tool itself); the sub-agent's internal tool calls are not separately rendered. See [`docs/harness-behavior.md`](harness-behavior.md) §6 for the operational evidence.

What is **lost** in headless mode:

- **Plan mode** (Claude Code's interactive plan/approve cycle) — REPL-only; no headless equivalent.
- **Implicit user-invoked Claude commands** — ordinary Claude sends are always model input. Interactive commands such as `/model`, `/clear`, and `/plugin` require a future explicit command surface if Switchboard chooses to expose them.
- **Manual compaction — on Antigravity only; it was never actually lost on Claude, and Codex gets it another way.** `/compact` is a slash command the Claude CLI marks `supportsNonInteractive`: passed as the positional it is intercepted locally, the model never sees it, and Switchboard ships it as the **Compact context** action (resolved 10.11). `codex exec` cannot compact, but Codex's experimental app-server can, and Switchboard drives a short-lived one for the same action. Antigravity's was feature-flag-gated, and although `agy -p "/compact"` compacts at 1.4.2, Switchboard has not built on it (every dispatch disables slash commands), so for it the capability is lost — and worse than lost, because a `/compact` **prompt** is answered by the model *claiming* the context was compacted while nothing is (Codex's `codex exec` does the same). That is why the capability is a per-harness predicate (`supports_manual_compaction`) rather than a prompt sent everywhere; [harness-behavior.md](harness-behavior.md) §3.9 carries the mechanism, the event protocol, and the residuals. All three auto-compact on their own regardless.
- **The harness's own TUI rendering** — Switchboard renders everything itself from the stream.

### Integration testing

Switchboard's per-harness adapters are exercised by a **live-harness test suite** that runs against the real, installed Claude Code, Codex, and Antigravity CLIs — not mocks. This is critical: adapter correctness depends on harness behavior we don't control (event vocabularies, exit codes, stream timing, session-file format), and fixture-only tests would silently lock in our current understanding while upstream releases drift. Live tests catch those regressions when a developer runs them locally.

**Live tests are developer-local, not CI.** Subscription auth tokens (the only supported auth in v1) tend to rotate on use and can be device-bound, which makes them brittle as CI secrets and creates a non-trivial blast radius if leaked. The trade-off: upstream CLI changes are detected reactively (when a developer runs `make test-live`) rather than proactively via scheduled CI. The fixture-driven adapter tests are the default suite, run in CI; live tests run on demand. Full policy in [AGENTS.md](../AGENTS.md) "Live testing against real harnesses."

To keep the live suite affordable in time and subscription cost, every test prompt is constrained to a small response (e.g., "reply with the single word 'ack'", not "write me a poem"). Modern Claude / Codex usage limits are generous enough that even a thorough suite runs in minutes for a negligible cost per run. The constraint is per-test response size, not test count.

Switchboard's own logic (workflow parser, prompt resolver, MCP client, normalized event dispatcher) is covered separately by ordinary unit tests with the harness mocked at the adapter boundary.


## 10. Form factor and distribution

### Form factor: single-binary desktop app

Switchboard ships as a **single-binary desktop application** rather than a TUI or browser-based tool. Reasoning:

- The UX vision (unified per-project transcript with per-agent attribution, real-time per-agent status sidebar, native-feeling controls, slick aesthetics) is desktop-shaped — TUIs can approximate it but always feel cramped at the high end.
- Single-binary distribution: download an installer or run a package-manager command, double-click. No language runtime prereq, no browser tab to manage, no separate server to start.
- Native OS integration: dock icon, system notifications, native file dialogs, proper window management, system tray.
- The "anyone who wants" audience benefits more from a polished desktop app than from either a TUI or a browser-tab UX.

### Framework: Tauri (Rust core + WebView frontend)

[Tauri](https://tauri.app/) is the chosen framework. Reasons:

- **Single small binary** (~3 MB Hello World, vs Electron's ~150 MB). Sub-half-second startup, low memory footprint.
- **OS-native WebView** for rendering — WebKit on macOS, WebView2 on Windows, WebKitGTK on Linux. ~99% of modern web tech works identically across platforms. (Linux's WebKitGTK lags WebKit-on-macOS in version and bug surface; sticking to widely-supported CSS/JS features avoids cross-platform rendering surprises.)
- **Rust core** handles backend logic: filesystem, harness adapters, MCP client, IPC handlers. Single-process app — no Python subprocess, no separate server.
- **Web frontend** (HTML/CSS/JS) renders the UI in the WebView and talks to the Rust core via Tauri's typed command system: the WebView calls Rust functions via `invoke()` (typed inputs and return values), and the Rust core streams events back via Tauri's event API (the harness streams Switchboard receives are republished as events the frontend subscribes to). Standard web tech, any framework. Event emission from the Rust core to the WebView is fire-and-forget; the core owns a bounded per-agent ring buffer that the frontend renders the latest state from. UI lag or a collapsed pane never blocks the harness adapter or the workflow engine — buffer sizing and per-event coalescing rules are implementation choices.
- **Native OS integration** via Tauri plugins (notifications, file dialogs, system tray, auto-updater). On Linux, system tray availability depends on the desktop environment (GNOME requires the AppIndicator extension); Switchboard falls back to a windowed-only mode where tray is unavailable.
- **Tauri 2.x** (released 2024) is mature with cross-platform desktop support and a growing plugin ecosystem.

Other options were considered (Electron, local web UI, TUI). Comparison and reasoning captured in [docs/research/desktop-framework-evaluation.md](research/desktop-framework-evaluation.md).

**Architecturally: one process.** Rust core + WebView are bundled together inside the Tauri app. Harness subprocesses (Claude Code, Codex) are spawned by the Rust core but live within Switchboard's process tree. There is no separate backend server, no sidecar process, no Python or Node runtime to install.

### Backend language: Rust

Follows from Tauri. The Rust core handles filesystem access, harness adapters (spawning and stream-parsing `claude -p` / `codex exec`), the MCP client (for prompts), and the Tauri command handlers the frontend invokes. Single-process app: no separate backend server, no language-runtime prereq for the user.

### MCP client

The MCP client uses the [official Rust MCP SDK (`rmcp`)](https://github.com/modelcontextprotocol/rust-sdk), currently **Tier 2** in the [MCP SDK Tiering System](https://modelcontextprotocol.io/community/sdk-tiers).

What Tier 2 means concretely vs Tier 1 (Python, TypeScript, Go, C#):

- Slower SLAs: issue triage within a month vs 2 days; critical bug fixes within 2 weeks vs 7 days; new protocol features within 6 months vs same-release.
- Smaller community for examples and prior art.
- Up to 20% of conformance tests may fail (vs 100% pass for Tier 1).

Functionally adequate for Switchboard: `prompts/list` and `prompts/get` are supported and stable, which is what we need. The Tier 2 risks (slow upstream evolution, slower bug response) are acceptable given the architectural wins of staying in Rust. Full discussion in the research note.

If MCP evolves faster than `rmcp` can track, fallback paths include (a) wrapping a Tier 1 SDK via FFI / sidecar, or (b) moving the MCP layer to a TypeScript companion process invoked over IPC. Both preserve the Rust core's other architectural wins; both are larger changes than we'd want to make casually but are not architectural rewrites.

### Frontend stack: Svelte + Tailwind CSS

The UI is built with **Svelte 5** and **Tailwind CSS**, with components from **shadcn-svelte** as needed. Reasons:

- Svelte produces smaller bundles than React with less boilerplate.
- Reactive model and minimal ceremony are well-suited to AI-agent-written code.
- Tailwind for styling; no separate component framework required.
- shadcn-svelte for design-system primitives (modal, tabs, accordion) when we want them.

React + Tailwind + shadcn/ui is a viable alternative if a future contributor or rewrite prefers the bigger ecosystem. The architectural decisions (Tauri shell, Rust core) don't depend on the frontend framework.

### Distribution: signed native binaries

Primary install paths per platform:

- **macOS**: `brew install switchboard` (via a Homebrew tap) or direct `.dmg` download.
- **Linux**: `.deb` / `.rpm` packages, or direct binary download for other distros.
- **Windows**: `.msi` installer or direct `.exe` download.

Cross-platform builds via Tauri's bundling pipeline. Code signing (Apple Developer ID for macOS, Authenticode for Windows) is required for friction-free installs and is part of the v1 release infrastructure work.

Tauri's built-in updater is wired in from day one so users get version updates inside the app.

For developers running from source: standard `cargo tauri dev` workflow.

## 11. Deferred decisions

Decisions explicitly **not made** in this document, to be addressed in later docs or after early implementation:

- **Long-lived agent processes.** Per-message spawn for v1; may revisit if latency dominates. Cold-start latency should be benchmarked once early in implementation (default-mode `claude -p` loads skills, hooks, MCP servers, plugins, CLAUDE.md, and auto-memory each turn); revisit if consistently >2s.
- **Visual workflow editor.** v1 is file-based, with agent-consumable authoring docs as the supported authoring path.
- **Granular permission / sandbox config.** v1 runs all three harnesses with maximum autonomy (skip-permissions on); the off / restricted-mode user experience is deferred. Plausible future directions: **config-driven tool allowlists** (YAML per project / per agent, passed through as `--allowedTools` / `--permission-mode`), **interactive permission prompts** (Switchboard intercepts denials at runtime and pops a modal asking the user to allow / deny / always-allow, then re-issues the turn — pending a probe of harness resume-after-denial mechanics), and **per-workflow permission scoping** (a workflow step declares its required tools, Switchboard restricts the harness for the duration). Codex's separate approval-policy vs sandbox-mode distinction is part of this same design space — collapsed into the single max-autonomy posture in v1.
- **Cross-session persistent agent memory.** Architecture should not preclude; not implemented in v1.
- **Global / cross-project agent templates.** Agents in v1 are project-scoped. A future direction lets users define reusable agent templates (personas) that can be invoked from any project — for example, a personal "writing editor" persona that knows your voice and applies across blog posts, docs, and emails, or a "domain expert" persona carrying institutional knowledge (a regulatory framework, your team's architecture conventions, a research methodology) reusable in any project that touches the area. Optionally surfaced via semantic search over the project context to suggest which template fits. Distinct from "Cross-session persistent agent memory" above (memory is what an agent remembers across sessions; global templates are which agents are available to spawn).
- **Multi-project workflows.** Each project is independent in v1. (Related to "Global / cross-project agent templates" above — both concern workflows that span more than one project.)
- **Workflow conditionals and branching.** v1 workflows are linear except for bounded iteration over a static list (Primitive 6). Conditional steps (`if reviewer flagged a bug, halt`), iterative-until-condition workflows (`iterate until tests pass`), race semantics (`wait_for_first` / first-of-N completion), nested loops, and dynamic iteration lists (computed from a prior step's output) are all deferred to v2+.
- **Per-workflow MCP tool selection / allowlists.** The v1 prompt/tool boundary (prompts normalized at Switchboard, tools per-agent) is a v1 simplification, not a permanent commitment. A future direction: workflow steps could declare their required MCP tools, and Switchboard could constrain the harness for that step's duration.
- **Compaction event normalization.** Whether either harness emits a structured event when auto-compaction fires is unprobed. If they do, `Compacted { agent, before_tokens, after_tokens? }` joins the normalized vocabulary; if not, the §9 vocabulary accepts that gap and the UI works from the context-utilization signal alone.
- **DAG visualization of in-flight workflows.** v1's workflow-progress surface (§7) shows current step, total steps, status — a linear view. Workflows are conceptually DAG-shaped (per §4 "Execution model"); a graph view that shows the actual execution shape with current/complete/pending nodes highlighted is a natural v2+ extension, especially as workflows grow with iteration and pause-for-user-input nodes.
- **In-app launch of the harness's interactive TUI** ("Switch to interactive mode" on an agent for actions Switchboard's headless surface can't reach — plan mode, `/model`, and the rest; manual `/compact` left this list when it shipped as an agent action, per resolved 10.11). Spawning the harness's terminal TUI from a desktop app requires OS-specific terminal-launching and lock-tracking complexity that doesn't earn its keep against the niche use cases. Users who need this today can quit Switchboard and run `claude --resume <session-id>` (or `codex exec resume`) themselves — sessions are real Claude/Codex sessions and survive Switchboard. Deferred to v2 if user demand surfaces.

## 12. Open questions

Aggregated from inline flags above, plus a few additional:

- **5.1** Exact workflow DSL keywords and structure. Resolved in `docs/workflow-spec.md`. The spec pins down the template-function surface for dynamic agent sets (`responses_from(...)` returning a name → text mapping for Switchboard-aware prompts; `aggregated_responses(...)` returning the same data pre-formatted as a single text blob for cross-platform prompts; `last_output(agent)` and `agent_names(agents)` helpers); how invocation-time list inputs (`reviewer_agents: [agent]`) flow into template variables; the iteration variable scoping rules from Primitive 6.
- ~~**5.2** Passthrough mechanism for Claude commands — namespacing.~~ **Resolved for Claude:** the ordinary composer never invokes Claude-local commands. Switchboard prompts occupy the `/` picker; future Claude commands require an explicit action. Other adapters retain their documented native CLI behavior.
- ~~**6.1** MiniJinja subset and template-available variables.~~ **Resolved in `docs/workflow-spec.md` §Templating** (supported / unsupported MiniJinja features, available variable scopes, built-in template functions).
- ~~**10.1** What does Switchboard do when an agent's "next assistant response" is a tool call rather than text?~~ **Resolved by hands-on probe:** the structured-stream harnesses run the model → tool_use → tool_result → model loop internally and emit a single terminal event per user-initiated turn (Claude Code: `result`; Codex: `turn.completed` / `turn.failed`). Switchboard always sees a complete turn — there is no "tool-call-only response" to handle. (Antigravity, added later, had no structured stream at the time this question was resolved and used process exit as its turn terminator. **Updated 2026-08-25 (agy 1.1.20):** it now emits a terminal `result` event on its `--output-format stream-json` control channel, which supplies the verdict; process exit remains the terminator. See §9 "Process model".)
- ~~**10.2** When two workflows reference the same agent, what happens? Disallow concurrent use? Queue? Refuse?~~ **Resolved by hands-on probe:** Switchboard enforces one in-flight turn per agent at the application layer. Manual compose-bar sends to a busy agent are queued (per-agent FIFO, in-memory; revised in M4); workflow-step collisions are refused with a clear error. Cross-agent dependency chaining stays out of v1. See §7 "Agent contention" and [docs/research/same-session-parallel-invocation.md](research/same-session-parallel-invocation.md). The harnesses themselves do not error on same-session parallel invocation — they silently corrupt (Claude Code: orphan branch in session tree) or conflate (Codex: interleaved transcript) — so this enforcement must live in Switchboard.
- **10.3 (partially resolved)** Persistence schema. **Resolved for what's shipped:** the project/agent registry is append-only JSONL under `<store>/{projects.jsonl, projects/<project-id>/registry.jsonl}`, and every harness's session locator lives on its `AgentRecord` (`session_locator`) — no per-agent session-link sidecar. `sessions/` holds the per-agent stream-only-metadata cache (`<agent-id>.meta.json` snapshot + `<agent-id>.turnmeta.jsonl` per-turn cost/overage append-log); the legacy `<agent-id>.jsonl` / `.antigravity.jsonl` session-link sidecars (and their modules) have been fully removed, their identity folded onto `session_locator` by a one-time migration. Switchboard-owned JSONL fails loud on corruption (see AGENTS.md). **Still open:** workflow-run checkpoints (M6+ work) — the on-disk shape for in-flight workflow state, atomicity guarantees on concurrent agent-spawn-during-write under that load, and the eventual pruning story. Mid-step recovery (resuming an interrupted in-flight turn) remains out of scope.
- ~~**10.4** Workflow versioning.~~ **Resolved (commitment).** Workflow runs execute against an immutable snapshot of the workflow file and its bound inputs, captured at invocation. Prompt resolution still happens at each step's dispatch (per §6 prompt resolution rules) — edits to a referenced prompt take effect on the next workflow invocation, not the in-flight run. Edits to the workflow file on disk after invocation do not affect the in-flight run or retries; the snapshot is what executes. Rationale: deterministic execution and deterministic retry; reload-on-retry would create incoherent "same run, different program" behavior given step-index checkpointing.
- ~~**10.5** Notifications when a workflow completes — terminal bell? OS notification? Just visible state in the UI?~~ **Resolved by §10 form factor commitment:** OS-native notifications via Tauri's notification plugin. See §7 "Watching a workflow run" for when notifications fire. Remaining UX details (which events notify, user opt-out controls) are implementation choices, not plan-level questions.
- **10.6** Multi-machine workflows (running Switchboard on a remote dev machine over SSH). Out of scope for v1, but the architecture should not fight it.
- ~~**10.7** Local prompt file format. Markdown body with YAML frontmatter is the working assumption; alternatives (pure YAML, plain `.txt` with separate manifest) should be evaluated against authoring ergonomics and round-tripping with editors.~~ **Resolved:** committed to markdown body with YAML frontmatter for v1. Schema documented in §6 "Authoring a local prompt".
- **10.8** Whether the local store and the MCP-server provider need to expose the same template-arguments contract (variable names, types, defaults) so a prompt can move between them without breaking workflow files. Working assumption: yes; the local file's frontmatter mirrors what an MCP `prompts/get` response would carry.
- **10.9 (monitoring)** `--bare` will become the `claude -p` default in a future Anthropic release ([source](https://code.claude.com/docs/en/headless)). When it lands, default `-p` no longer auto-loads skills, hooks, plugins, MCP servers, or CLAUDE.md, and Switchboard must explicitly pass `--mcp-config`, `--agents`, `--plugin-dir`, `--settings`, `--append-system-prompt`, etc. to preserve current behavior. Mitigation: harness command-line construction is centralized from day one (§9 "Process model"). Action: monitor Anthropic release notes; flip the helper when announced. Background in [docs/research/archive/claude-code-headless.md](research/archive/claude-code-headless.md).
- **10.10 (monitoring)** Headless Claude slash-command support. Claude Code now executes some commands in `-p` mode: user-defined commands, skills, and MCP prompts may expand into a model turn, while built-ins such as `/plugin` can return zero-turn local feedback. Switchboard deliberately bypasses that parser for ordinary Claude sends. A future explicit command surface should reevaluate support command-by-command; the Agent SDK remains an alternative transport. Historical upstream context: [anthropics/claude-code#837](https://github.com/anthropics/claude-code/issues/837) and [#38505](https://github.com/anthropics/claude-code/issues/38505).
- ~~**10.11** Compaction strategy.~~ **Resolved: manual compaction is a per-harness action, shipped for Claude and (since 2026-10-12) Codex; Switchboard still writes no summaries of its own.** The premise that headless `/compact` did not exist was wrong — it is a slash command the Claude CLI marks `supportsNonInteractive`, discoverable only by reading the binary's command table, not `--help` (2026-09-16 probe; [harness-behavior.md](harness-behavior.md) §3.9). Claude agents therefore get a **Compact context** action that queues like a send; Codex's equivalent needs the experimental app-server (the same transport cost as resolved 10.14) and Antigravity's is behind a remote feature flag, so both stay unwired and the action is hidden for them. The two standing parts of the old assumption hold: Switchboard does **not** implement its own summarization, and the auto-compact threshold (`--autocompact` / `autoCompactWindow`) remains the harness's knob rather than a Switchboard setting — a user who sets it in `~/.claude/settings.json` already gets that behavior on every dispatch. The "fork from checkpoint with summary" alternative is dropped; real compaction supersedes it. **2026-10-12 update: Codex is wired** (`docs/implementation_plans/2026-10-11-codex-compaction.md`). The app-server's cost turned out to be small: the quota read already started a short-lived `codex app-server` per request, and compaction uses the same pattern, with no long-lived server. Codex agents now get the same **Compact context** action. Antigravity's stays hidden behind its remote flag.
- ~~**10.12** Model→max-context map maintenance.~~ **Resolved (commitment).** No bundled model→max-context map ships in v1. Each harness sources the value from whatever it makes available: Claude reads `contextWindow` per turn from the stream's `result.modelUsage.<model>`; Codex enriches `task_started.model_context_window` from the session file post-terminal (per resolved 10.15); Antigravity exposes no context window at all, so `usage.context_window` stays `None` and the per-agent context-utilization bar is hidden for its agents (per the §7 sidebar matrix). The harness-asymmetric sourcing is documented in the §9 SessionMeta source table; the "what the user sees" implications are documented in the §7 sidebar matrix.
- **10.13 (monitoring)** Compaction as a **workflow step**, and a Codex path that does not need the app-server. The manual half of this closed with 10.11 — Claude's headless `/compact` existed all along and now backs the Compact context action — so what remains open is compaction the *workflow* can schedule rather than the user, and the Antigravity asymmetry. (Codex's manual compaction shipped 2026-10-12 through a short-lived app-server, per 10.11; a `codex exec` path would only remove the exposure to an experimental protocol.) The open Anthropic feature requests ([anthropics/claude-code#5643](https://github.com/anthropics/claude-code/issues/5643), [#39275](https://github.com/anthropics/claude-code/issues/39275), [#39574](https://github.com/anthropics/claude-code/issues/39574), [#26488](https://github.com/anthropics/claude-code/issues/26488)) track an *officially documented* surface, which is worth having given the current one is an undocumented command-table property; Codex's equivalent remains undocumented outside the app-server RPC.
- ~~**10.14** Codex non-interactive fork.~~ **Resolved for v1: option (a).** Fork is unavailable for Codex agents in v1 — the Fork affordance is offered only on Claude Code agents and is hidden for Codex agents; pressing `⇧⌘↵` there refuses with the reason rather than silently doing nothing. Workarounds (b) copy session JSONL and (c) re-feed summarized prior context are deferred to v2+ if user demand surfaces. The asymmetry is documented in §9 and the M4 deliverables. **2026-08-10 update:** a headless Codex fork path now exists — the experimental `codex app-server` exposes a `thread/fork` JSON-RPC method (probed @ 0.146.0; see [harness-behavior.md](harness-behavior.md) §3.5). The v1 decision stands, but the deferral rationale changes: no longer "no headless path," now "requires driving the app-server as a second Codex integration surface alongside `codex exec` — a new process dependency deferred pending user demand." **2026-10-11 update:** that rationale no longer holds. `codex exec fork` (added in 0.148.0) forks through the same `codex exec --json` transport as an ordinary turn, so wiring Codex fork needs no new process dependency. Whether to wire it is open; the v1 decision has not been revisited. **2026-10-12 update: revisited, and wired** (`docs/implementation_plans/2026-10-11-codex-fork.md`). The compose box's Fork works for Codex agents through a promptless `codex exec fork` followed by an ordinary first turn, which locks the parent only while Codex creates the fork rather than for the fork's whole first turn (§7). Option (a) no longer applies to Codex; it still describes Antigravity.
- ~~**10.15** Should the Codex adapter read the session file (`~/.codex/sessions/...jsonl`) in addition to the `--json` stream?~~ **Resolved (commitment).** The Codex adapter reads the session file on turn completion to enrich the normalized event stream with fields the `--json` stream omits (`model_context_window`, full reasoning blocks, `session_meta` for the SessionMeta event; rate limits were read here too until 2026-09-19, when they moved to an account query). Multiple §7 and §9 commitments now depend on this (per-turn context-utilization for Codex, RateLimitEvent timing, SessionMeta). What remains as implementation detail: tail-vs-completion timing for any future live-stream enrichment, and the lookup-strategy mechanics for the date-partitioned session path (see the archived `research/archive/codex-cli-observed.md` research note).
- **10.16** Disk usage of harness session files. Both harnesses persist transcripts indefinitely (Claude Code at `~/.claude/projects/<encoded-cwd>/*.jsonl`, Codex at `~/.codex/sessions/YYYY/MM/DD/...`; Codex compresses a session file untouched for a week, see `harness-behavior.md` G40). A long-lived project with many agents and many turns will accumulate. Should Switchboard offer pruning, surface totals, or otherwise manage this? Out of scope for v1, but the architecture should not preclude it.
- **10.17** Network failure and retry policy. What does Switchboard do when a turn fails mid-workflow because of a transient API error or network blip? Working assumption: a single configurable retry on transient errors (rate-limit, 5xx) before marking the step as failed. Permanent errors (auth, invalid model, denied content) fail immediately. To be detailed in §7 once we have an implementation footprint.
- **10.18** Stall detection. A turn with no stream events for T seconds is ambiguous (genuinely hung vs slow tool). UX (passive surface, prompt-to-cancel after threshold, or some other affordance) deferred to implementation, including a probe of whether either harness emits reliable heartbeats during long operations.
- **10.19** Hard per-turn timeout. Distinct from 10.18 (passive stall detection — observation-only). Should Switchboard impose its own active per-turn timeout that hard-kills the subprocess after T seconds regardless of activity? Open sub-questions: default value (none / 5min / configurable?), per-workflow override, user-configurability, surfacing as `TurnEnd { outcome: Failed { kind: Timeout, ... } }` (the `FailureKind` enum already accommodates this — see system-design §9 / `docs/implementation_plans/2026-05-12-v1-m1-scaffolding.md` M1.3). Defer until there's concrete demand; runaway costs in long workflows could surface this as a real need.
