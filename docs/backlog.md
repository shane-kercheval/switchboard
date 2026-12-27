# Deferred improvement ideas

This file lists improvements to Switchboard that were deferred on purpose, each with enough evidence that you can pick one up later without re-deriving it. Nothing listed is scheduled, and no approach in it is decided.

Each kind of item has one home:

- A bug in a harness, or in how Switchboard handles one (its adapter, stream parser, or session-file reader), goes in the gap register, `docs/harness-behavior.md` §4.
- A harness capability Switchboard hasn't built goes in the capability watchlist, `docs/harness-behavior.md` §8, including one whose availability on that harness is unprobed. The rows waiting there include reading Claude's account usage while no turn is running, and a Tools line on Codex agents' Environment card.
- Everything else goes here, including app bugs outside harness handling.

Each entry has the same five parts: what a user would get, what we know and how we know it, why it waits, a candidate approach, and where the detail is. When an entry is built or dropped, delete it.

## Slow actions have not been checked for a pending state

**What a user would get.** Every action that waits on slow work shows that it is working, with a spinner or a control disabled without an error, rather than looking frozen or showing an error before the work finishes. Slow work means a call to an MCP prompt server (a prompt provider added in Settings) or any other round trip from the window to the Rust side that can take noticeable time. Whether any action looks frozen today is not established.

**What we know.**

- The owner requested this on 2026-06-21 and kept it out of the workflows refactor being planned then. Source: the notes the orchestrating agent (the agent coordinating that work) kept of that conversation, which are outside the repo.
- That refactor built one case: picking a workflow whose prompt comes from an MCP server. If that prompt is not cached yet, the form shows a spinner and "Resolving prompts…" in place of its fields, while the form's fetch (`describe_workflow_form`) waits for, or starts, one prompt sync. If the sync ends without the prompt, the form says whether the server failed, needs sign-in, or lacks the prompt. Read from source on 2026-10-29.
- Where `PromptService` (`crates/prompts/src/service.rs`) can wait, read from source on 2026-10-29:
  - `list()` reads an in-memory cache.
  - `get()` reads the cache for an MCP prompt, and reads every file in the local prompt folders for a local prompt.
  - `sync()` asks every MCP prompt server for its prompts, each bounded by a timeout. `sync_if_generation()` reuses a finished sync instead of rebuilding only when a sync has finished since the caller last checked and that sync covered the current provider configuration. A provider change after that sync forces another rebuild.
  - `render()` calls the server's `prompts/get` only for an MCP prompt, and renders local and built-in prompts in the app.
  - `sign_in_mcp_provider`, `test_mcp_connection` and `test_saved_mcp_provider` wait on the network.

**Why it waits.** It is a sweep across every part of the window rather than one fix, and no slow path has been listed or timed, so its size is unknown.

**A candidate approach.** This is recorded, not decided. One option is to list every action that waits on the Rust side or an MCP server, time the slow ones, and give each a pending state that is not an error, as the workflow form has.

**Where the detail is.**

- `docs/implementation_plans/2026-06-21-workflows-refactor.md`, the bullet "Pending vs. error for the unresolved state (latency UX)", for why the workflow form's wait is not an error. The plan describes an earlier version of the form's fetch.
- `desktop/src/lib/components/WorkflowComposer.svelte` (the `workflow-resolving` state) and `describe_workflow_form` in `desktop/src-tauri/src/lib.rs`.
- `PromptService` in `crates/prompts/src/service.rs`.

## Switching projects keeps every opened project's transcripts in memory

**What a user would get.** Switchboard's memory stops growing with each project opened during a session, so a user who keeps the app running for days doesn't need to restart it to get memory back. This assumes transcripts are what grows, which is unmeasured.

**What we know.**

- The owner reported on 2026-10-03 that the installed app's WebKit content process (the macOS process that runs Switchboard's window) was using about 2.4 GB of resident memory after two days running. No capture was kept, and it is one reading, not a trend.
- The window keeps every agent's turns in memory in `transcripts` (`desktop/src/lib/state/index.svelte.ts`), keyed by agent id. Only `unregisterAgents` and the test-only `_testing.reset()` delete entries. Switching projects (`activateProject` in `desktop/src/lib/state/workspace.svelte.ts`) calls neither, so every project opened in a session keeps its transcripts in memory until the app quits. Read from source on 2026-10-29.
- `unregisterAgents` runs when an agent is removed (in this window or by another client), when a project is deleted, and when a project is removed while it is loading. Read from source on 2026-10-29.
- It is not shown to be a leak. No heap snapshot has been taken, so how much of the 2.4 GB is transcripts is unknown.
- Two guards in `desktop/src/lib/state/workspace.svelte.ts` decide whether a project's transcripts load. `loadStarted` marks a project whose opening path (open the project, list and register its agents, load its transcripts) has run, and switching back to such a project skips that path. `hydrationStarted` makes `hydrateProject`, which loads the transcripts, return `"skipped"` for a project it has already loaded. `maybeRefreshProject` already re-reads a project's transcripts on switch-back when a session file changed, by clearing only `hydrationStarted` and calling `hydrateProject`. Read from source on 2026-10-29.

**Why it waits.** No measurement shows what grows, so there is no evidence yet that freeing transcripts would reduce memory.

**A candidate approach.** This is recorded, not decided. It starts with a measurement: a heap snapshot after each project open and each switch, to see what grows. If transcripts are the cause, one option is to drop the transcripts of projects not on screen and reload them from disk when the project is opened again, through `hydrateProject`.

**Where the detail is.**

- `transcripts` and `unregisterAgents` in `desktop/src/lib/state/index.svelte.ts`.
- `activateProject`, `hydrateProject`, `maybeRefreshProject`, `loadStarted` and `hydrationStarted` in `desktop/src/lib/state/workspace.svelte.ts`.
- The deferral was agreed in review on 2026-10-03. Source: the orchestrating agent's notes of that conversation, outside the repo.

## A forward that fails while held can lose the user's text

A forward sends other agents' latest replies to the agents you pick, with any text you type. If a source agent is still working, Switchboard holds the forward until that reply is done. A prompt forward does the same through a saved prompt, filling the prompt's arguments with the replies.

**What a user would get.** A forward that fails while it is held never loses the text you typed or its error message, and never adds its sources to a different message you started meanwhile.

**What we know.**

- When a held forward fails, the compose bar puts it back so you can edit and resend it: `restoreForward` does this for a plain forward and `restoreForwardPrompt` for a prompt forward, both in `desktop/src/lib/components/ComposeBar.svelte`.
- Every failure reaches them: you cancel the forward, a source fails or has nothing to forward, the call to the Rust side errors, or the composed message is over 768 KiB. Switchboard chose that ceiling to leave room under macOS's limit on a command's arguments and environment (`MAX_PROMPT_BYTES` in `crates/harness/src/adapter.rs`, copied in `desktop/src/lib/promptSize.ts`).
- Both functions run inside the compose bar that sent the forward, and the window destroys and rebuilds the compose bar when you switch projects (`{#key selection.activeProjectId}` in `desktop/src/App.svelte`). The held forward itself survives the switch, because `heldForwards` (`desktop/src/lib/state/heldForwards.svelte.ts`) keeps it in a store keyed by project.
- Three cases lose something:
  1. You switch to another project and back while the forward is held. The restore runs in the destroyed compose bar, so the compose bar you return to shows neither your text nor the error.
  2. Without switching, you start a new message while the forward is held. The restore leaves the new message alone, so none of the forward's text comes back. A plain forward still adds its source chips to the new message.
  3. After a switch away and back, the destroyed compose bar's final save (`persistComposeNow`) writes the out-of-date contents it held into the saved compose draft.
- The comment above `restoreForward` documents all three. Read from source on 2026-10-29.

**Why it waits.** A patch for one case would leave the other two, and the one option recorded for closing all three, below, changes the whole forward lifecycle rather than one failure path.

**A candidate approach.** This is recorded, not decided. One option is to move the forward's dispatch, hold and restore out of the compose bar into the project-scoped store layer, which survives the rebuild as `heldForwards` does, so that nothing depends on the compose bar that sent the forward still existing. Tests for it would cover all three cases, for both plain and prompt forwards.

**Where the detail is.**

- The comment above `restoreForward` in `desktop/src/lib/components/ComposeBar.svelte`, which records the deferral.
- `desktop/src/lib/state/heldForwards.svelte.ts`.
- The agreement to defer all three cases together was made in review on 2026-10-03. Source: the orchestrating agent's notes of that conversation, outside the repo.

## A Claude turn's cost relies on a session-file read that a new field might replace

Since Claude Code 2.1.277, the cost and token totals on a resumed turn's `result` event cover the whole session so far, not the turn. The Claude adapter gets the turn's share by subtracting the total Claude saved in the session file at the end of the previous turn (the last `cost-state` record), which it reads before the turn starts. That is gap G39 in `docs/harness-behavior.md` §4, closed on 2026-09-22. On Claude Code 2.1.312, the `result` event also carries `model_usage_since_last_result`. Its name suggests usage since the previous `result`.

**What a user would get.** Nothing they can see: a turn's cost and tokens stay the same. The adapter would read one field instead of reading the session file before each resumed turn.

**What we know.**

- On turns with one `init`-to-`result` cycle, `model_usage_since_last_result` equalled the share the adapter computes by subtraction. Source: the Claude Code 2.1.312 review (2026-10-28), PR #148, section "Not probed".
- The field is present on 2.1.312 and absent on 2.1.302: PR #148 diffed the keys of every stream event between those two versions. The first release from 2.1.303 to 2.1.312 that carries it was not identified.
- It has not been probed on a turn with several cycles. A turn has several when a subagent Claude started in the background finishes: the same `claude -p` process then runs one more cycle per completion (G22 in `docs/harness-behavior.md` §4). The subtraction applies to the final `result`, and whether the new field there covers the last cycle or the whole turn is unknown.
- Anthropic does not document the field (PR #148).
- A CLI without the field, such as 2.1.302, would need the subtraction as a fallback, or Switchboard would have to require a version that carries it.

**Why it waits.** It would change nothing a user sees, and the field is undocumented and unprobed on turns with several cycles.

**A candidate approach.** This is recorded, not decided. One option is to probe a turn in which a background subagent finishes, compare the field on every `result` with the adapter's subtraction, and, if they agree, replace the subtraction with the field. The live test `live_claude_resumed_turn_reports_its_own_usage_not_the_sessions` (`crates/harness/tests/live.rs`) checks that two completed turns' costs and output tokens add up to the session's saved total, so it would catch a replacement that got a turn's share wrong.

**Where the detail is.**

- G39 in `docs/harness-behavior.md` §4: the cumulative totals, the subtraction, and its edge cases (a cancelled turn, a fork's first turn, a `/context` report, a session continued on an older CLI).
- [PR #148, the Claude Code 2.1.312 review](https://github.com/shane-kercheval/switchboard/pull/148), section "Not probed", where the review declined to adopt the field.
- `UsageSeed` in `crates/harness/src/parser.rs`, `read_usage_seed` in `crates/harness/src/claude_code/session_file.rs`, and `read_usage_seed_for` in `crates/harness/src/claude_code/mod.rs`.

## An agent's card lists Switchboard's own MCP server, which Switchboard turns off

**What a user would get.** An agent's Environment card marks Switchboard's own MCP server (agent access) as off for that agent, rather than listing it among the servers the agent has. Today a user who checks the card after reading in Settings that the agents Switchboard starts don't get the server sees it listed and can conclude the block failed.

**What we know.**

- The setup copy registers the server for every folder: Claude Code with `--scope user`, Codex in `~/.codex/config.toml`. Each Claude Code and Codex run then gets the server turned off (`docs/harness-behavior.md` §3.13).
- The card's MCP list comes from the harness's config files. Codex: `crates/harness/src/codex/config.rs` reads `~/.codex/config.toml` and the folder's `.codex/config.toml`, called from `codex/mod.rs` when the session's details are emitted. Claude Code: when a project opens, `crates/harness/src/claude_code/session_file.rs` calls `claude_code/config.rs`, which reads the user, local, and project scopes. Read from source on 2026-11-14.
- After a live Claude turn, the list comes from Claude Code's startup event instead, and that event leaves a denied server out (observed 2026-11-14 at 2.1.321 with entries at local scope). So a Claude card lists `switchboard` after a project reopens and drops it after the agent's next turn. A Codex card always lists it.
- A server read from a config file is shown by name only, with no status label or dot (`AgentEnvironment.test.ts`, "draws no status dot for config-file servers").
- The Settings copy and `docs/mcp-server.md` say that an agent's card lists the MCP servers in its configuration, so it can still show `switchboard` there.

**Why it waits.** The mismatch misleads but changes nothing an agent can do, and a correct label needs the block's own matching to reach the display code, including the transcript-load path, which doesn't have the agent access port today.

**A candidate approach.** This is recorded, not decided. A label must come from the same code that builds the block, so the card never says "off" for an entry the run left on. Two examples: a Codex entry the lookup skips, such as one in a file it can't parse, and a Claude Code `mcp-remote` bridge under another name, which `deniedMcpServers` doesn't match. For Codex that means calling the lookup in `crates/harness/src/codex/own_server.rs`. For Claude Code it means the name and URL patterns in `own_server_settings` (`crates/harness/src/claude_code/mod.rs`), never the bridge's arguments. The card would also need a neutral tone and a label for the new status (`desktop/src/lib/agentEnvironment.ts`).

**Where the detail is.**

- `docs/harness-behavior.md` §3.13, for what each harness turns off and what it misses.
- `desktop/src/lib/agentEnvironment.ts`, for the card's rule of showing what is configured rather than hiding it.

## Quit does not wait for an agent another action is already stopping

**What a user would get.** Quitting Switchboard always waits until every running agent has stopped, including one that is being removed at that moment, so neither `agy` nor a command it started keeps running after the app exits.

**What we know.**

- Quit (`finish_orderly_quit` in `desktop/src-tauri/src/lib.rs`) builds its lists of agents and projects from `agents_by_id` and `projects`, then runs `drain_agents_then_release_locks`, which calls `Dispatcher::shutdown_agent` for each listed agent. Read from source on 2026-11-20.
- Removing an agent (`remove_agent_impl` in `desktop/src-tauri/src/commands.rs`) stops its actor through `Dispatcher::remove_agent`, which marks the slot `Closing` while it waits, and removes the agent from `agents_by_id` only once the actor has stopped. So quit lists the agent, but its `shutdown_agent` returns at once because the slot is already `Closing` (`begin_close` returns `None`), by design: the other caller owns the drain.
- Deleting a project (`delete_project_impl`) and changing a project's folder (`set_project_directory_impl`) start with `begin_maintenance`, which removes the project from `projects` and its agents from `agents_by_id` before stopping them. So quit does not list those agents at all.
- Either way, a quit that starts while one of those actions is still stopping an agent does not wait for that agent. It can release the project's lock and exit while the agent's turn is still being cancelled, and exiting ends the other action's wait too. What that leaves running is not checked; the expectation is that `agy`, and the commands G52's cleanup would have ended, can keep running.
- The trigger is narrow: an agent with a running turn is removed, or its project deleted or moved, and the user quits within the seconds stopping it takes. Found in review of the G52 fix on 2026-11-20; it predates that change.

**Why it waits.** The fix changes how the dispatcher stops agents for every harness and for each path above, which is outside the change that found it.

**A candidate approach.** This is recorded, not decided. The fix has two parts. First, quit finds every agent the dispatcher is still running or stopping, from the dispatcher's own slots, rather than from `agents_by_id`; alternatively it waits for any project change in progress to finish. Second, a caller that finds a slot already `Closing` waits for a completion signal the first caller fires once the actor has stopped, instead of returning at once. A shared completion signal alone fixes only the removal case. A test would overlap each of the three actions with a quit while the adapter is paused in its kill path, and assert that the quit's drain returns only after the actor has stopped.

**Where the detail is.**

- `Dispatcher::shutdown_agent`, `Dispatcher::remove_agent` and `begin_close` in `crates/dispatcher/src/lib.rs`.
- `begin_maintenance` in `desktop/src-tauri/src/commands.rs`, and `finish_orderly_quit` in `desktop/src-tauri/src/lib.rs`.
- G52 in `docs/harness-behavior.md`, whose quit claim names this exception.

## Quit can leave an account usage read running

**What a user would get.** After confirmed Quit, a quick relaunch would not overlap an account usage read left running by the previous Switchboard process.

**What we know.** Quit stops agent work and the MCP server but does not close admission to window usage reads or wait for all readers to finish. The window can request a refresh while Quit drains turns. A fake child in its own process group continued after its parent exited on macOS. No surviving real CLI process has been observed during Switchboard Quit. In the `agy` 1.5.25 overlap probe, normal usage reads finished within a few seconds.

**Why it waits.** This is an app shutdown gap that already affects Codex window reads and MCP reads. Fixing it crosses both paths and needs a separate lifecycle review.

**A candidate approach.** Stop admitting reads at confirmed Quit, cancel and reap active children before exit, and cover reads that are still waiting for PATH or checking the CLI version. Leave refreshes alone when the window is hidden or the Quit dialog is cancelled. Test with a pending refresh and a stalled fake child.

**Where the detail is.** See `finish_orderly_quit` in `desktop/src-tauri/src/lib.rs`, the account readers in `desktop/src-tauri/src/commands.rs` and `desktop/src-tauri/src/ops/usage.rs`, and the overlap probe in [Harness behavior](harness-behavior.md) §7.4.

## An agent card does not say it is waiting on a forward an MCP client made

**What a user would get.** When an agent such as an orchestrator calls Switchboard's MCP `forward` tool to send one agent's answer to another, the recipient's card reads "Waiting for" and the source agent's name while the forward waits for that source to finish, as it already does for a forward the user holds in the compose bar.

**What we know.** Read from source on 2026-11-20.

- The card's waiting state (`deriveAgentActivity` in `desktop/src/lib/state/agentActivity.svelte.ts`) reads two things the window holds: forwards held by its own compose bar (`heldForwards.svelte.ts`) and the steps of running workflows (`workflows.svelte.ts`).
- An MCP forward waits inside `ops::send` (`desktop/src-tauri/src/ops/send.rs`): `render_body` composes the body, waiting on a source that is mid-turn, and only after that does the send call `desktop_sync.ensure_ready` and dispatch. No event reaches the window during that wait, so the window has nothing to show until the send is admitted, when the card starts showing "Working".

**Why it waits.** It needs a new event from the Rust side, and its lifecycle (start, release, cancel, timeout, the window reloading meanwhile) is the larger part of the work. The card already shows the recipient as working once the forward is sent.

**A candidate approach.** This is recorded, not decided. One option is for `compose_forward` to emit a "forward held" event on the project's channel with the forward id, sources and recipients, and a matching release event on every exit path, which the window would merge with its own held forwards.

**Where the detail is.**

- `render_body` and `compose_forward` in `desktop/src-tauri/src/ops/send.rs`.
- `heldForwardTargets` in `desktop/src/lib/state/agentActivity.svelte.ts`.

## An agent renamed during a workflow run shows idle instead of waiting

**What a user would get.** An agent's card reads "Waiting for" while a running workflow has a later step that sends to it, even if the agent was renamed after the run started.

**What we know.** Read from source on 2026-11-20.

- The engine maps each step's agent names to ids once, from the roster at run start (`resolve_named_agent_ids` in `desktop/src-tauri/src/workflow.rs`), so a renamed agent still gets its step.
- The run's step info (`WorkflowStepInfo`) carries only those start-time names (`resolve_step_display` in `desktop/src-tauri/src/workflow_commands.rs`). The card compares them with the agent's current name (`workflowTargets` in `desktop/src/lib/state/agentActivity.svelte.ts`), so after a rename it finds no match and reads idle until the agent's own step starts.
- `rename_agent_impl` does not refuse a rename while a run is going.

**Why it waits.** The fix changes `RecipientRef`, which is written into run files and returned by the MCP `list_workflow_runs` tool, for a case that needs a rename in the middle of a run.

**A candidate approach.** This is recorded, not decided. One option is an optional `agent_id` on the literal `RecipientRef`, filled where the run starts from the same name-to-id map the engine uses, with a serde default so older run files still read. The card would then match later steps by id.

**Where the detail is.**

- `resolve_step_display` and the run start that calls it in `desktop/src-tauri/src/workflow_commands.rs`.
- `workflowTargets` in `desktop/src/lib/state/agentActivity.svelte.ts`.

## A workflow recipient written as an expression shows as raw template text

**What a user would get.** A workflow step addressed to a recipient expression such as `{{- reviewer -}}` or `{{ reviewer | trim }}` shows the bound agent's name in the run's progress view, and that agent's card reads "Waiting for" before its step, as it does for `{{ reviewer }}`.

**What we know.** Read from source on 2026-11-20.

- The engine resolves both examples: `pure_expression` in `crates/workflow/src/template.rs` strips the optional whitespace-control dashes from a whole-string `{{ ... }}` recipient, and `resolve_agent_refs` evaluates what remains as an expression. The result must be an agent name or a list of names; an expression that gives anything else, such as a number from `length`, fails the step.
- The display layer does not: `single_var` in `crates/workflow/src/display.rs` requires a bare `{{ name }}`, so `{{- reviewer -}}` and `{{ reviewer | trim }}` are classified as literals and shown verbatim. The progress view then shows the raw template, and the agent card never matches it to an agent.
- No built-in workflow uses dashes or a filter in a recipient.

**Why it waits.** It predates the agent card's waiting state and is a separate fix in the workflow crate.

**A candidate approach.** This is recorded, not decided. One option is for the display to resolve a recipient the way the engine does, through `pure_expression` and the same expression evaluation over the run's bound inputs, with tests for `{{- name -}}` and `{{ name | trim }}`.

**Where the detail is.**

- `single_var` in `crates/workflow/src/display.rs` and `pure_expression` in `crates/workflow/src/template.rs`.

## A prompt server that moves to a new authorization server gets the old refresh token

**What a user would get.** When an OAuth prompt server starts naming a different authorization server, Switchboard shows the provider as needing sign-in, and sends nothing from the old sign-in to the new server.

**What we know.** Read from source on 2026-12-10, at rmcp 3.13.0.

- Each time Switchboard builds a provider's OAuth client (`build_oauth_client` in `crates/prompts/src/service.rs`), it fetches and validates the server's metadata again and installs it with `set_metadata`. The token endpoint therefore comes from whichever authorization server the prompt server names now.
- The stored registration records the issuer it was registered with (`OAuthRegistration::issuer` in `crates/prompts/src/oauth.rs`). Switchboard compares it with the current issuer only during sign-in (`registration_is_compatible` in `crates/prompts/src/signin.rs`), and never before a token refresh.
- rmcp 3.13's `initialize_from_store` clears stored credentials whose issuer differs from the current metadata's, but it skips the check when the stored issuer is absent. `ProviderCredentialStore::load_sync` builds the credentials with `StoredCredentials::new`, which leaves the issuer absent, so the check never runs.
- So after such a move, the first refresh after Switchboard next builds the provider's OAuth client, and so reads the new metadata, sends the old refresh token and client id to the new authorization server's token endpoint. Switchboard keeps a built client until the app quits, the user signs out, removes the provider, or re-registers it, so this is usually the first refresh after the next launch. Not reproduced.
- rmcp 2.2 checked the issuer only in the browser sign-in callback, never against stored credentials before a refresh, so this predates the upgrade to rmcp 3.

**Why it waits.** It needs a prompt server to change its authorization server, which no known server has done, and it was found while upgrading rmcp, outside that change's scope.

**A candidate approach.** This is recorded, not decided. One option is for `load_sync` to pass the registration's issuer through `StoredCredentials::with_issuer`. rmcp would then clear the tokens on a mismatch, `clear_sync` keeps the registration, and the provider would show "needs sign-in". The next sign-in re-registers, because `registration_is_compatible` sees the new issuer. Two constraints on that fix: rmcp compares the two issuers as exact strings, while sign-in compares them after normalizing through the preflight's `as_identifier` (so a trailing slash or a host's case does not count as a change), so the issuer passed to rmcp must be one that compares equal whenever sign-in's comparison does; and `build_oauth_client` ignores the `bool` that `initialize_from_store()` returns, so the fix must make sure a `false` (tokens cleared, no client id configured) still ends in "needs sign-in". Today it would, because `get_access_token` then finds no tokens and returns `AuthorizationRequired`, but a test should pin it. A test would change the issuer the fake authorization server reports between sign-in and refresh.

**Where the detail is.**

- `build_oauth_client` in `crates/prompts/src/service.rs`, and `load_sync` and `clear_sync` in `crates/prompts/src/oauth.rs`.
- `AuthorizationManager::initialize_from_store` in rmcp 3.13.0, `src/transport/auth.rs`.

## A client without a session drops MCP calls silent for 60 seconds, until rmcp ships rust-sdk#1421

**What a user would get.** An orchestrating agent connected to Switchboard's MCP server without a session, as Claude Code connects, gets an answer from every tool, never a dropped call, while an agent in the project is slow to start a turn or a filesystem the tool reads is slow to answer. Switchboard also drops the code it carries only to work around `rmcp`.

**What we know.**

- A client that connects on protocol 2026-07-28 has no session, and `rmcp` 3.13.0 sends such a call's HTTP status and headers only with the call's first message (`serve_negotiated_request_directly` in `src/transport/streamable_http_server/tower.rs`). It waits so that it can choose the status the 2026-07-28 spec requires for some errors, 400 or 404, and until then it sends nothing, not even its SSE keep-alive comments. Claude Code drops a request whose status has not arrived after 60 seconds. Measured with Claude Code 2.1.337 on 2026-12-10. A client with a session, such as Codex 0.174.0, receives the status at once and is not affected.
- [rust-sdk#1421](https://github.com/modelcontextprotocol/rust-sdk/pull/1421), open since 2026-11-01, fixes this in `rmcp`: a call still silent after one keep-alive interval gets `200` with an SSE stream, then keep-alive comments. Switchboard sets that interval to 15 seconds (`SSE_PING` in `mcp/server.rs`), so with the fix every call gets its status at 15 seconds. On 2026-12-11 it was not merged and not in the pending 3.14.0 release.
- Until then, Switchboard makes `rmcp` send the status early, for calls whose client sent a progress token:
  - A wait sends its first progress notification 5 seconds into the call (`FIRST_PROGRESS_AFTER` in `ops/wait.rs`), then one every 60 seconds, for up to an hour.
  - `list_projects` and `list_agents` run under the same budget (`listing` in `mcp/tools.rs`), and a listing still running at the hour ends with `ListingTimedOut`, an error saying it changed nothing.
  - Without a token there is no progress to send: a wait returns what it has at 50 seconds, and a listing runs to its end, because Claude Desktop's Chat mode sends no token and still accepts a result after 72 seconds.
- These tools have no such budget, so until the fix ships, a call to one of them that sends nothing for 60 seconds is dropped. What can make each one take longer than 60 seconds, read from the code on 2026-12-10 and not measured:
  - `archive_project` runs the busy check `list_projects` runs (`project_is_busy` in `ops/read.rs`), which asks the actor of each agent in the project whether the agent has work. An actor answers no check while it is starting a turn, so the check waits until the turn has started.
  - `remove_agent` asks the agent's actor whether it would accept a send (`accepts_now`), which waits the same way, and then waits for the actor to shut down (`remove_agent_impl`).
  - `read_workflow_run` can ask an agent's actor which recipients are unfinished, for each send in the run whose state is no longer held in memory (`current_send` and `journal_fallback` in `ops/send.rs`), and that question waits the same way.
  - `read_conversation`, `read_reply`, and `read_latest_reply` read the project's journal and the agents' session files, so their time grows with those files' size. They ask no actor. Whether any real session file takes 60 seconds to read is not known.
  - `describe_workflow` waits for a prompt sync when the workflow names a prompt that is not cached yet. The sync queries the MCP prompt servers in parallel, each held to 10 seconds (`PROVIDER_TIMEOUT` in `crates/prompts/src/service.rs`), so it stays well under 60 seconds unless it waits behind a sync already running.
- `list_projects` calls `is_dir()` on each project's working directory (`list_projects_impl` in `commands.rs`), and `list_agents` reads the project's agent registry from the store (`list_project_agents_readonly_impl`, called from `ops/read.rs`). Both run synchronously, before the listing's first progress notification can be sent, so a stalled filesystem, such as a disconnected network mount holding a working directory, blocks the call with no progress. Read from the code, not measured.
- Each step of a real turn start has its own bound, such as 10 seconds for `codex --version`, so an actor that does not answer for 60 seconds has not been observed. The listings' case was reproduced only with a test adapter that holds the turn start open (`holding_dispatch`).

**Why it waits.** The fix belongs in `rmcp`, and rust-sdk#1421 makes it for every tool at once. Covering the tools above from Switchboard would need a design for each: a timeout partway through `archive_project` or `remove_agent` can leave the change made or half made, so the error cannot say the call changed nothing. No real call to these tools has been seen to take 60 seconds.

**When rust-sdk#1421 ships.** Upgrade `rmcp` to the first release that contains it, then:

1. Remove `FIRST_PROGRESS_AFTER` and its tests, so a wait sends its first progress notification 60 seconds in.
2. Remove the listings' budget (`listing` in `mcp/tools.rs`) and the `ListingTimedOut` error with its error code and tests, so a listing runs to its end for every client.
3. Keep a wait's progress every 60 seconds. Claude Code abandons a call that sends no progress for 300 seconds, whether or not the call's status has arrived.
4. Run `make test-live-claude`. The 65-second `wait_send` in `live_claude_client_*` must still return its result, which shows that the status at 15 seconds and the keep-alive comments keep Claude Code from dropping the call.
5. Delete this entry, and add the result to "Later observations" in `docs/research/mcp-client-behavior.md`.

**Where the detail is.**

- `docs/research/mcp-client-behavior.md`, the 2026-12-10 entry under "Later observations", for Claude Code's 60-second limit and how it was measured.
- [rust-sdk#1421](https://github.com/modelcontextprotocol/rust-sdk/pull/1421) and its reviews, for the fix and its one cost: an error a handler returns after the keep-alive interval arrives in a `200` response instead of a 400 or 404.
- `CallContext::listing` in `desktop/src-tauri/src/mcp/tools.rs` and `WaitBudget` in `desktop/src-tauri/src/ops/wait.rs`, for the budget the listings and waits run under.

## The Antigravity picker keeps its own list of effort levels

**What a user would get.** When Google gives an Antigravity model a new effort level, such as `max`, every picker offers it as soon as a maintainer adds it to the model table, `desktop/src/lib/antigravityModels.json`. Today the maintainer also has to edit the window's own list. Users see no difference.

**What we know.** Read from source on 2026-12-10.

- `EFFORT_OPTIONS.antigravity` in `desktop/src/lib/agentSelection.ts` is the hardcoded list `["low", "medium", "high", "xhigh"]`. `effortSupportFor` filters each model's levels from the table through it, and `AgentSelectionEditor.svelte` offers it as the effort quick choices for every Antigravity model.
- `ANTIGRAVITY_LEVEL_ORDER` in the same file ranks the levels, `max` included, for the fallback level `resolveModelChange` picks when a new model does not take the agent's effort. A level missing from that ranking can appear in the picker but is never picked as a fallback.
- The Rust side reads the levels from the table, and `EFFORT_LEVELS` in `crates/harness/src/antigravity/mod.rs` already includes `max`. So a level added only to the table would reach the MCP tool descriptions and be accepted over MCP while the picker hides it.
- In `desktop/src/lib/agentSelection.test.ts`, "offers every effort level the model table lists, for offered, left-out and retired models" fails when a table level is missing from the window's list, and "offers XHigh only to models that take it" pins the four-level list. A mismatch therefore fails `make test` and cannot ship.

**Why it waits.** No wrong list can ship, so the cost today is one extra edit that a failing test names. The fix changes how three picker paths build their options, which was outside the change that made the MCP tools list model ids and moved the Claude Code and Codex lists into JSON files.

**A candidate approach.** This is recorded, not decided. One option is to read a known model's levels from its own table entry instead of filtering them through a global list, and to build the quick choices from the levels of the current models (`models` and `left_out`), so a level that only a retired model takes is not offered. Keep the ranking separate from `EFFORT_LABELS`, which holds display names only. Tests would show that `max` can be selected and is picked as a fallback.

**Where the detail is.**

- `EFFORT_OPTIONS`, `effortSupportFor`, `ANTIGRAVITY_LEVEL_ORDER` and `resolveModelChange` in `desktop/src/lib/agentSelection.ts`, and `AgentSelectionEditor.svelte`.
- The two tests named above, in `desktop/src/lib/agentSelection.test.ts`.

## The Environment card shows Codex skills without descriptions

**What a user would get.** The Skills list on a Codex agent's Environment card shows each skill's one-line description under its name, so a user can tell what a skill does without opening its folder.

**What we know.**

- Since Codex 0.176.0 (openai/codex#65812), the `omit_skill_descriptions` feature is on by default; `codex features list` shows `omit_skill_descriptions stable true` at 0.177.3. Each `host_skills` entry in the session file's `world_state` record then carries a name and a path only, such as `- imagegen: (file: r1/imagegen/SKILL.md)`. A session file written by 0.174.0 has `- imagegen: Generate or edit raster images... (file: r1/imagegen/SKILL.md)`. Both examples are Codex's own bundled system skills.
- The reader records no description for such an entry and expands its path to an absolute one (`crates/harness/src/codex/world_state.rs`, gap G59 in `docs/harness-behavior.md` §4). The card shows a description only when one is set (`desktop/src/lib/components/AgentEnvironment.svelte`), so a Codex card lists skill names only. A user who turns the feature off in their Codex config gets descriptions again, because Codex then writes them.
- Each skill's `SKILL.md` starts with YAML front matter holding `name` and `description` (checked on 2026-12-12 in `$CODEX_HOME/skills/.system/create-statusline/SKILL.md`, one of Codex's bundled system skills).

**Why it waits.** It is a new behavior rather than a fix: Switchboard would read files that Codex and plugins own, for a display-only list.

**A candidate approach.** This is recorded, not decided. When an entry has a path and no description, read `description` from the front matter of the `SKILL.md` at that path, with a size limit, and leave the description empty when the file is missing or has no such field. Doing it where the session details are built would cover live agents and reopened ones.

**Where the detail is.**

- `docs/harness-behavior.md` §3.10, for the `host_skills` format and how the reader parses it.

## Deleting an agent as its reply ends can leave a wait running until its timeout

**What a user would get.** An agent that waits on a message the user typed in the window gets its answer as soon as the last unfinished recipient is deleted, instead of possibly staying blocked until the wait times out.

**What we know.**

- The delay needs three things: a message typed in the window to one or several agents, a `wait_send` or `wait_any_send` call waiting on it, and the last unfinished recipient deleted after a completed `turn_end` and before its `agent_idle`, while its harness process is still exiting. The wait must already have found that recipient unfinished. For `wait_any_send`, every other message it waits on must be unfinished too.
- A failed or cancelled turn does not cause the delay, provided its outcome was journaled. The dispatcher writes the outcome before it emits `turn_end`, so the wait that `turn_end` wakes already counts that recipient as finished.
- The deletion itself does not wake the wait. The wait checks again only when `SendLedger` (the host's record of sends and workflow runs, in `desktop/src-tauri/src/ops/ledger.rs`) changes, and an agent stopped at that point emits no event for the turn that ended. Any other change does wake it, such as another agent's lifecycle event, a workflow's progress, another send recorded in the ledger, or the `message_failed` events the deleted agent emits for messages it still had queued.
- If nothing else changes the ledger, the wait runs to its timeout: at most 50 seconds, or an hour when the client can be kept waiting. The last check and the reading of the replies then share up to 5 more seconds. If the journal is read in that time, the wait reports the send as done and the deleted recipient as `started`, which means its outcome could not be confirmed. Otherwise it reports the send as not done, with no recipients.
- Measured on 2026-12-26 with a temporary host test: a wait with a 5-second timeout, and the agent deleted about 0.41 seconds in.

  | Dispatcher                                                             | Several recipients | One recipient      |
  | ---------------------------------------------------------------------- | ------------------ | ------------------ |
  | Before the `agent_idle` fix                                            | returned at 0.41 s | returned at 5.00 s |
  | With the `agent_idle` fix                                              | returned at 5.01 s | returned at 5.01 s |
  | With the fix, and `SendLedger` notified after `remove_agent_impl` ends | returned at 0.42 s | returned at 0.42 s |

- The `agent_idle` fix is [Stop archiving a project from hanging the app](https://github.com/shane-kercheval/switchboard/pull/195). Before it, a query to an idle agent emitted `agent_idle`. With several recipients, the wait's own query to a finished recipient woke the wait again without pause, so it noticed the deletion by accident. With one recipient, the delay is older than that fix.
- Changing the project's folder or deleting the project stops agents the same way, so the same delay is expected there. Read from source, not measured.

**Why it waits.** The delay needs a deletion within the short time a harness takes to exit, and it ends by itself. The fix changes three host operations (removing an agent, changing a project's folder, and deleting a project), which needs its own review, and the pull request that found it fixes a hang in ordinary archiving.

**A candidate approach.** This is recorded, not decided. Add a `SendLedger` method that wakes its waits, and call it from `remove_agent_impl`, `set_project_directory_impl` and `delete_project_impl`. The review of the `agent_idle` fix set these requirements:

- Notify only after the actor has stopped and the stored record is settled. A wait woken earlier rereads the old state and goes back to waiting.
- Once the actor has stopped, notify whether the store write succeeded or failed. A failed write does not restart the actor's work, so without the notification the wait would stay blocked.
- Don't treat the return of `Dispatcher::shutdown_agent` or `Dispatcher::remove_agent`, or the result of the store write, as proof that the actor has stopped. When another caller is already stopping the agent, `shutdown_agent` returns at once, and `remove_agent` deletes the record and returns without waiting for the actor.
- Fix `wait_agent` on a deleted agent separately. `Dispatcher::accepts_now` answers `false` for a removed agent, so that wait keeps waiting even when woken.

Tests would start a wait, delete the agent while its process is exiting, and assert that the wait returns before its timeout, with one recipient and with several, and do the same for a folder change and a project deletion.

**Where the detail is.**

- The "Known limit" comment on `unfinished_recipients` in `desktop/src-tauri/src/ops/send.rs`, and `wait_until` in `desktop/src-tauri/src/ops/wait.rs`.
- `remove_agent_impl`, `set_project_directory_impl` and `delete_project_impl` in `desktop/src-tauri/src/commands.rs`.
- `Dispatcher::remove_agent`, `Dispatcher::shutdown_agent` and `Dispatcher::accepts_now` in `crates/dispatcher/src/lib.rs`.

## A Claude agent's context gauge does not show how close it is to compacting

Claude Code compacts a conversation when it nears its auto-compact window, which can be smaller than the model's context window. On current models with a 1M window, Anthropic is rolling out a default auto-compact window of 400,000 tokens. Switchboard's gauge divides by the model's context window.

**What a user would get.** The gauge on a Claude agent's card would show how close the conversation is to being compacted. An Opus 5.6 agent holding 350,000 tokens would read about 88% of 400K instead of 35% of 1M, so a compaction would no longer come as a surprise at 37%.

**What we know.** Measured on Claude Code 2.1.358 on 2026-12-26, except where a source is named.

- With a 400,000 window, compaction starts at about 367,000 tokens. A Haiku 5.5 session that grew past it compacted at 366,075. Copies of small sessions with an edited token count compacted at 380,000 on Opus 5.6 and at 367,200 on Haiku 5.5, and did not at 340,000 on Opus or 366,800 on Haiku. Anthropic documents the same 367,000.
- A conversation already past 400,000 tokens keeps the 1,000,000 window until it compacts. Anthropic documents this, and copies at 450,000 on Opus 5.6 and at 401,000 on Haiku 5.5 did not compact.
- The user's own setting overrides the default for each model. With `autoCompactWindow` set to 1,000,000 for `claude-opus-5-6`, the 380,000 copy did not compact.
- The gauge's window is `modelUsage.contextWindow` from each turn's `result` event, and it stays 1,000,000. Nothing else Switchboard reads on an ordinary turn carries the smaller window.
- `/context` reports the smaller window as `raw_max_tokens`, but only for a conversation under 200,000 tokens. Above that it reports 1,000,000, although the conversation still compacts at 367,000. The context breakdown comes from `/context`, so for the same agent it shows 400K while the gauge shows 1M below 200,000 tokens, and both show 1M above.
- Run in an empty throwaway session (`--no-session-persistence`), `/context` took about 1.7 seconds, made no model call, cost nothing and left no session file.

**Why it waits.** An early compaction loses no session, and Switchboard marks it in the transcript when it happens. The gauge would have to repeat Claude's rules for choosing the window, and those are still changing. Until this is built, `docs/limitations.md` tells users about the 37% reading.

**A candidate approach.** This is recorded, not decided. The Claude adapter would run `/context` in an empty throwaway session once for each model and project folder, because a project's settings can set the window too, and keep the window it reports. A turn's `context_window` would then be that window while the conversation fits in it, and the model's context window once the conversation is larger or when the read fails. The gauge, the figures the MCP server returns and the compaction marker already use `context_window`, so they would follow without a change of their own. It has three risks:

- **The stored window goes stale** when Anthropic changes the default, or the user changes the setting, while Switchboard is running. The gauge is then wrong until the next read.
- **Switchboard would copy rules that Claude owns.** The rule for conversations past 400,000 tokens is one. Another is that Claude raises the window for a conversation whose system prompt, tools and instruction files exceed about 180,000 tokens, which a read in an empty session may not show. A change to either makes the gauge wrong with no error.
- **The gauge and the breakdown would disagree above 200,000 tokens instead of below**, because `/context` reports 1,000,000 there. The breakdown would need the same correction.

**Where the detail is.**

- `docs/harness-behavior.md` §3.3, for the measurements, what decides the window, and the other places that do not report it.
- [Compaction near 400K on a 1M model](https://code.claude.com/docs/en/model-config#compaction-near-400k-on-a-1m-model) in Claude Code's documentation, for the default, the models it covers and the exceptions.
- `crates/harness/src/parser.rs`, where the adapter selects `contextWindow` from `result.modelUsage`, and `crates/harness/src/context_report.rs`, which reads `raw_max_tokens`.
- `desktop/src/lib/contextOccupancy.ts` and `desktop/src-tauri/src/ops/context.rs`, the two copies of the gauge's rule, with their shared cases in `desktop/tests/fixtures/context-occupancy.json`.
