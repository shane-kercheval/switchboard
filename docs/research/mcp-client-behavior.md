# Research: How MCP clients handle long calls, progress, and large results

**Captured:** 2026-10-10
**Versions:** Claude Code 2.1.289 (CLI, interactive and `-p`); Codex CLI 0.161.0 (model GPT-6-Astra, medium effort); Claude Desktop 2.31226.1 (Chat, and Code in Local mode) through `mcp-remote` 0.14.3; probe server on `rmcp` 1.7.0.
**Decision:** Every `wait_*` call defaults to 50 seconds, and a call that carries no progress token is capped there. A call with a progress token may ask for up to an hour, with progress every 60 seconds (from 2026-12-10, the first 5 seconds into the call; see "Later observations"). Results stay under 25,000 serialized characters (superseded: the MCP plan's revision 10 sets 100,000 for every client). No client needs MCP tasks. Claude Desktop uses `mcp-remote`, and Codex is configured per folder, in a trusted orchestration folder (both superseded 2026-11-14: Desktop's Code tab uses the Claude Code entry, named `switchboard`, and `mcp-remote` serves Chat under the name `switchboard-chat`, since with two entries named `switchboard` the Code tab calls through the bridge; Codex is configured in `~/.codex/config.toml`; see "Later observations"). Details and the measurements behind each are in "Decisions this note settles".
**Consumed by:** [implementation_plans/2026-10-09-mcp.md](../implementation_plans/2026-10-09-mcp.md) (M0; the numbers M1, M3, and M4 use)

## Question

Switchboard's MCP server will offer `wait_send`, `wait_agent`, and `wait_workflow`: tools that
block until agent work finishes or a timeout passes. Agent turns take minutes. Before any
product code depends on it, we need to know, for Claude Code, Codex, and Claude Desktop:

1. How long a tool call may run before the client gives up, and whether progress
   notifications extend that.
2. Whether a long call blocks the session, or (Claude Code) moves to the background and
   delivers its result to the model when it settles, and whether that result starts the
   model working if the session is idle.
3. Whether a model told "not done, call again" keeps calling, gives up, or re-sends.
4. How a large tool result reaches the model: whole, cut, or saved to a file.
5. What each client declares at `initialize`, in particular MCP tasks support.
6. Whether Claude Desktop can reach a local HTTP server through `mcp-remote`, and which
   Codex configuration keys the installed version accepts.

What the docs said, as of 2026-10-10, and what the measurements found:

| Claim | Source | Measured |
|---|---|---|
| Claude Code: 5-minute idle limit for HTTP servers, reset by a progress notification | <https://code.claude.com/docs/en/mcp> | Confirmed. Overrides named in its error: a per-server `timeout` (ms) or `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT` |
| Claude Code: a call still running after 2 minutes moves to the background; its result arrives as a task notification | same | Confirmed, including in an idle session |
| Claude Code: results over 50,000 characters, or over `MAX_MCP_OUTPUT_TOKENS` (25,000 tokens), are saved to a file | same | Confirmed: the cut is between 49,500 and 50,500 characters of text |
| Codex: `tool_timeout_sec` defaults to 60 seconds | Codex MCP docs (<https://learn.chatgpt.com/docs/extend/mcp?surface=cli>, formerly developers.openai.com/codex/mcp) | **Wrong for 0.161.0: the default is 300 seconds** ("timed out awaiting tools/call after 300s") |
| Claude Desktop: URL connectors are reached from Anthropic's cloud, so local servers run over stdio | <https://claude.com/docs/connectors/building/mcpb> | Consistent: `mcp-remote` over stdio works in Chat and in Code → Local; Code → Cloud cannot see the server |

## Setup

What was run, on a Mac with all three clients signed in.

1. `cd tools/mcp-probe && cargo run --release --locked`, with `MCP_PROBE_TOKEN` set so the
   token survives restarts. (The probe was removed after M4's manual session;
   `git log -- tools/mcp-probe` finds its source.) The probe logs every request and tool event to
   `mcp-probe-log.jsonl` in that folder (never the token).
2. Clients, configured so that no user configuration file was changed except Claude
   Desktop's:
   - **Claude Code:** `claude --mcp-config mcp.json --strict-mcp-config --allowedTools
     'mcp__mcp-probe__*'` in a scratch folder, where `mcp.json` holds
     `{"mcpServers":{"mcp-probe":{"type":"http","url":"http://127.0.0.1:8765/mcp","headers":{"Authorization":"Bearer <token>"}}}}`.
     Interactive sessions ran in tmux; `-p` runs used `--output-format stream-json`.
     `claude mcp add` was not exercised; it writes the same server entry.
   - **Codex:** `codex exec` (and once the interactive TUI) with
     `-c 'mcp_servers.mcp_probe.url="http://127.0.0.1:8765/mcp"'`,
     `-c 'mcp_servers.mcp_probe.bearer_token_env_var="MCP_PROBE_TOKEN"'`, and
     `-c 'mcp_servers.mcp_probe.default_tools_approval_mode="approve"'`. Without the last key,
     `codex exec` refuses every MCP call: "MCP tool call requires approval, but approval policy
     is never".
   - **Claude Desktop:** an `mcpServers` entry in `claude_desktop_config.json`:
     `"command": "<absolute path to npx>"`, `"args": ["-y", "mcp-remote@0.14.3",
     "http://127.0.0.1:8765/mcp", "--header", "Authorization:${AUTH_HEADER}"]`, and `"env":
     {"AUTH_HEADER": "Bearer <token>", "PATH": "<node's bin folder>:/usr/bin:/bin"}`. The
     absolute path and `PATH` are needed when Node comes from nvm, because Desktop does not
     read the shell profile. `--allow-http` and `--transport http-only` are not needed for
     `127.0.0.1` (tested from the command line with and without each). Measured in Chat and in
     Code with "Local" chosen; Code with "Cloud" does not get the server's tools.
3. The probe's printed setup snippets predate these findings: its Codex block lacks
   `default_tools_approval_mode`, and its Desktop entry uses a bare `npx` plus two flags that
   are not needed.

## How to read the log

Each experiment is one prompt typed into the client. `tool_start` and `tool_end` give exact
timings. A client that gives up shows in one of two ways:

- **It sends `notifications/cancelled`,** or ends the session. The tool's `tool_end` then
  reads `cancelled by client` at that moment. Claude Code, Codex, and Desktop all did this.
- **It hangs up without cancelling.** `rmcp` does not drop a tool call's future when the
  HTTP connection closes, so the call runs on and logs `completed` even though nobody
  received the result. The transcript, not the log, is the evidence in that case. The
  `dropped (client went away)` outcome only appears when the probe itself stops.

The probe's own `rmcp` server also ends a session after 300 seconds without any session
event (`SessionConfig::keep_alive`, default 300 s, in
`rmcp-1.7.0/src/transport/streamable_http_server/session/local.rs`). A progress notification
counts as an event; a silent tool call does not. A silent call longer than 300 seconds is
therefore cancelled by the server, whatever the client allows (Codex run with
`tool_timeout_sec = 900`, below).

## Results

Claude Code is the CLI (2.1.289). Desktop is Claude Desktop 2.31226.1 in Code → Local mode
unless the row says Chat. Codex is 0.161.0 in `codex exec` unless the row says TUI. "Inline"
means the result reached the model whole, in the conversation.

| Exp | Claude Code | Codex | Claude Desktop |
|---|---|---|---|
| E1 protocol version, tasks? | Tries `server/discover` at `2026-07-28` first (the probe answers 422), then `initialize` at `2025-11-25`. Capabilities `elicitation`, `roots`. **No tasks.** | `initialize` at `2025-06-18`. Capabilities `elicitation`. **No tasks.** | `initialize` at `2025-11-25` as `claude-ai (via mcp-remote 0.14.3)` (Chat) or `local-agent-mode-mcp-probe (via mcp-remote 0.14.3)` (Code → Local). Capabilities `extensions.io.modelcontextprotocol/ui`, `roots` (Local only). **No tasks.** |
| Progress token sent with `tools/call`? | Yes | Yes | **No, in either mode** |
| E2 30 s | Inline | Inline (31 s) | Inline (32 s, Chat and Local) |
| E2 70 s | Inline | Inline (71 s). The model's code cell returns "still running" after about 30 s and the model polls it with a `wait` tool until the result arrives Local: **fails at 60.0 s**: Desktop sends `notifications/cancelled` with reason `SdkError: Request timed out`; the model sees "Error: Request timed out". Chat: **inline** (72 s), no cancel |
| E2 130 s | Moved to the background at 120 s; result delivered as a task notification at 130 s | Inline (131 s), after polling | Not run in Local: fails at 60 s. Not run in Chat |
| E2 330 s | Background at 120 s, then **aborted at 300 s**: "sent no response or progress for 300s; aborting". Same in `-p` (332 s) | **Fails at 300 s**: "timed out awaiting tools/call after 300s" | Not run in Local: fails at 60 s. Not run in Chat |
| E3 330 s with progress (60 s interval) | Completes (interactive, backgrounded; and `-p`, 334 s, inline) | **Fails at 300 s** (333 s): progress does not extend Codex's limit | Not run: no progress token, so no progress can be sent |
| E3 1800 s with progress | Completes; 29 progress notifications; delivered as a task notification | — | — |
| Codex, `tool_timeout_sec = 900` | — | 400 s with progress: **completes**. 335 s without progress: the probe's server cancels the session at 305 s (its 300-s keep-alive), and Codex waits until 900 s before failing | — |
| E4.1 backgrounded, session usable, result delivered | Yes, yes, yes. `/tasks` lists the call with "status working · 90% · 3 progress notifications so far" | — | — |
| E4.2 idle session resumes by itself | **Yes.** The turn ended at 120 s; when the result arrived about two minutes later, Claude started a new turn on its own and reported it | No backgrounding: the turn stays open while the model polls the call, so the result is always seen in the same turn (50 s run) | No backgrounding below 60 s: a 52-s call returned in the same turn |
| E5 loop, `wait_seconds` 20 | 9 checks, 21.7–22.7 s apart; finished with the word | 9 checks, 21.3–21.8 s apart; finished | 8 checks, 22.1–22.4 s apart (one 27.0 s); finished |
| E5 loop, `wait_seconds` 50 | not run | 4 checks, 51.7–52.1 s apart; finished | 4 checks, 52.2–52.5 s apart; finished, no timeout |
| E6 20,000 | Inline | Inline (20,001) | Inline (20,002) |
| E6 45,000 | Inline; also inline at 49,500 | **Cut in the middle** (45,001): the model gets about 10,000 tokens (40,150 characters), head and tail kept, with "Warning: truncated output (original token count: 11251)" and "…N tokens truncated…" | Inline (45,002) |
| E6 60,000 | Saved to a JSON file; the model sees a 2 KB preview and the path. The cut is between 49,500 (inline) and 50,500 (file) characters of text | Cut in the middle to about 10,000 tokens Local: saved to a file with a 2 KB preview, as Claude Code (60,002). Chat: **inline**, whole (60,002) |
| E6 120,000 | Over the token limit: saved to a text file with **no preview**, only an error and the path. Asked to, the model read the file with shell tools | Cut in the middle to about 10,000 tokens | Same as Claude Code (120,002) |
| Idle session expired by the server, next call | Got 404, re-initialized, re-sent the call; ran once; nothing visible to the model | TUI, six idle minutes: the same (404, re-initialize, re-send, ran once) | `mcp-remote` got 404, re-initialized (`mcp-remote-reinit-1`), re-sent; ran once (Chat and Local) |
| E7 configuration | Not exercised (used `--mcp-config`) | See "Codex configuration" | `mcp-remote` 0.14.3 works against `http://127.0.0.1` without extra flags; Chat and Code → Local only |

Chat's upper limits were not measured past 72 seconds and 60,002 characters, because the
decisions below already stay inside Code → Local's tighter ones.

### Codex configuration

Verified against 0.161.0:

- `url` and `bearer_token_env_var` connect; the docs also list `http_headers`,
  `env_http_headers`, and `http_headers_helper` (not exercised).
- `default_tools_approval_mode = "approve"` is required for unattended use. The docs list the
  values `auto`, `prompt`, `writes`, and `approve`, and per-tool overrides under
  `tools.<tool>.approval_mode`.
- `tool_timeout_sec` raises the 300-second default (900 worked).
- **Per-folder configuration exists, for trusted folders only.** A `[mcp_servers.…]` block in
  `<folder>/.codex/config.toml` connected when the folder was trusted (a git repository, trust
  set through `-c projects=…`) and was not loaded at all when it was not trusted (the probe
  saw no request).
- With this model, Codex calls MCP tools from inside a JavaScript code cell
  (`await tools.mcp__mcp_probe__slow(...)`), which returns "still running" after about 30
  seconds and is then polled with a `wait` tool. Both the polling and the 10,000-token cut
  in E6 come from that cell, not from the MCP client. The cut matches the size of Codex's
  `tool_output_token_limit` setting, if that is what applies (a guess, from the setting name
  in the binary).

## Decisions this note settles

Each with the measurement that settles it.

- **Default `timeout_seconds` for `wait_*`: 50 seconds.** Claude Desktop's Code → Local mode
  cancels any call at 60.0 s (E2 70 s) and sends no progress token, so nothing can extend
  that. Chat tolerated 72 seconds but also sends no token. 50-second waits completed in
  Desktop, Codex, and Claude Code (E5).
- **How the server applies per-client limits: by the progress token, not the client's
  name.** A call without a progress token is capped at 50 seconds, because the server cannot
  keep it alive (Desktop, and anything built on the same SDK default). A call with a token may
  ask for up to 3,600 seconds. The tool descriptions say who should ask for more: in Claude
  Code a long wait moves to the background and its result wakes the session (E4), so it is
  the better choice there; in Codex stay under 300 seconds unless the user raised
  `tool_timeout_sec`, because progress does not extend Codex's limit (E3). Client names were
  rejected because Desktop's embeds the user's server name
  (`local-agent-mode-<name>`) and a wrong guess fails silently; a wait that outlives Codex's
  limit fails loudly and the caller retries with a shorter one.
- **Progress cadence: 60 seconds,** whenever the client sent a token. Claude Code's idle
  limit is 300 seconds (E2), and `rmcp`'s session keep-alive is 300 seconds; 60-second
  progress kept a call alive for 1,800 seconds (E3). Progress is also what keeps the
  server's own session alive, so a wait with a token must never go silent.
- **Server session keep-alive: keep `rmcp`'s 300-second default, and add a test.** Clients
  whose session expired while idle reconnect and re-send the call without the model noticing
  (Claude Code, Codex's TUI, `mcp-remote`). The server holds no per-session state of its
  own, so losing a session loses nothing. What the default does constrain is a silent call
  over 300 seconds, which the two rules above rule out. M3 should test that a wait with a
  progress token survives past 300 seconds.
- **Result budget: 25,000 serialized characters** (superseded by the MCP plan's revision 10:
  100,000 for every client, with each client's own limit applying on top). Codex keeps only
  about 10,000 tokens of a
  result, cutting the middle (E6), and this numbered text ran 4.0 characters per token; JSON
  with escapes and code runs denser, so 25,000 characters stays under 10,000 tokens at 2.5
  characters per token. Claude Code's file cut at 50,000 characters is looser. The cost is
  more `read_send_output` pages for long replies. Placeholder was 40,000, which Codex would cut.
- **MCP tasks: not needed.** No client declares support (E1).
- **Claude Desktop path: `mcp-remote`,** with an absolute `npx` path and a `PATH` entry in
  the snippet, in Chat or Code → Local. No in-repo bridge. The README must say Code → Cloud
  cannot use it. (Superseded 2026-11-14 for Code → Local, which should use the Claude Code
  entry at user scope: when an `mcp-remote` entry of the same name sits beside it, the Code
  tab calls through the bridge. `mcp-remote` remains the path for Chat. See "Later
  observations".)
- **Codex configuration shown in Settings:** a `[mcp_servers.switchboard]` block with `url`,
  `bearer_token_env_var` (or `http_headers`), and `default_tools_approval_mode = "approve"`,
  placed in `.codex/config.toml` of a trusted folder that is not any project's folder. Codex
  agents Switchboard launches then do not see the tools, the same folder rule as Claude Code.
  Putting it in `~/.codex/config.toml` would give every launched Codex agent the tools.
  (Superseded 2026-11-14: the block goes in `~/.codex/config.toml`, and Switchboard turns the
  server off for each Codex run it starts. See "Later observations".)

### Other findings the plan should absorb

- A tool call keeps running on the server after its client hangs up without cancelling (see
  "How to read the log"). For `wait_*` this is harmless, since waits end at their timeout;
  the M3 test that disabling the server ends in-flight calls checks the cancellation path.
- Claude Code's backgrounded call "does not survive exiting this session" (its own message).
  A `wait_send` lost that way loses nothing; the send keeps running in the app.
- `rmcp` 1.7 answers Claude Code's `server/discover` with 422, and Claude Code falls back to
  `initialize`. Harmless today; worth rechecking when `rmcp` is upgraded.

## Later observations

Measurements made after the milestones, each with how it was made.

- **2026-10-14, the result size declaration in Claude Desktop's Code tab.** An orchestration
  session in Desktop's Code tab (Local environment; the session ran Claude Code 2.1.295 inside
  Desktop) called `read_conversation` on a server whose every tool declared
  `_meta["anthropic/maxResultSizeChars"]` of 100,000. A 54.7 KB result was saved to a JSON file
  and the model shown a 2 KB preview and the path; a 98,132-character result came back as an
  error, "exceeds maximum allowed tokens", saved to a text file with no preview. Both are the
  session's own messages, quoted by the orchestrating agent. The same day, `claude -p` 2.1.296
  from the terminal delivered a 99,163-character `read_conversation` result inline in three
  configurations: the server passed with `--mcp-config` with tool search off, the same with it
  on, and the server registered with `claude mcp add` in the orchestration folder (Sonnet; the
  raw `stream-json` tool result inspected). The versions differed, so these runs alone do not
  separate "Desktop drops the declaration" from "2.1.296 started honoring it"; a third-party
  report from July 2026 of Desktop's Code agent dropping per-tool `_meta` while the CLI honors
  it points at Desktop
  (<https://claudeissues.com/issue/78478-bug-claude-desktop-code-agent-drops-mcp-per-tool-meta-anthropic-maxresultsizecha>).
  The error on the 98 KB result shows a token limit in play alongside the 50,000-character
  one; at the 2.5 characters per token assumed above, 45,000 characters of dense JSON stays
  under 25,000 tokens. What followed: a per-call `max_chars` on the five result-bearing tools
  (the MCP plan's revision 34).
- **2026-10-14, Claude Code's text caps, from its documentation** (<https://code.claude.com/docs/en/mcp>,
  "Tool search for MCP server authors"): server instructions, and the description of a tool
  that loads upfront, are cut at 4,096 characters; a description loaded through tool search at
  16,384; the model sees only the text before the cut. Our instructions are about 2,900
  characters and the longest tool description 1,650. A test pins the instructions under 4,096.
- **2026-10-18, Claude Code's text caps rechecked, from its documentation**
  (<https://code.claude.com/docs/en/mcp>, "Tool search for MCP server authors", read that
  day; the installed CLI was 2.1.301). Unchanged since the entry above: server instructions,
  and the description of a tool that loads up front, are cut at 4,096 characters; a
  description loaded through tool search at 16,384; the model sees only the text before the
  cut. A tool loads up front, and keeps the shorter limit, when tool search is off, when the
  tool is marked to load up front, or when its server is exempt from deferral. Two facts the
  entry above lacked. First, before v2.1.296 the shorter limit was 2,048 characters (and
  before v2.1.295 it applied to every description), so the 4,096 figure holds from v2.1.296
  on. Second, `CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH` replaces both limits with one number
  of the user's choosing (v2.1.280 or later). The documentation also says to put critical
  details and the words a model would search for near the start. What followed (the MCP
  plan's revision 47): the instructions list every tool near their start and are 3,555
  characters; a test keeps them under 4,096, and another keeps every tool description under
  4,096 (the longest is 2,516).
- The Codex figure in E6 (about 10,000 tokens kept, head and tail, with a warning and a marker
  where it cut) was measured on Codex 0.161.0 and has not been rechecked since.
- **2026-11-14, long waits in Claude Desktop's Code tab, and keeping the server from the agents
  Switchboard starts.** Versions: Claude Code 2.1.321 (CLI), Codex 0.165.0, Antigravity 1.5.3,
  Claude Desktop 5.11492.5. The Code tab session that checked which entry it uses reported
  Claude Code 2.1.325, from its transcript's `version` field and its executable's path. The
  wait and result-size measurements ran in the same app the same day and are assumed to be
  2.1.325 too.
  - **Code tab, measured by the user.** Through the `mcp-remote` entry, `wait_send` with
    `timeout_seconds` 600 returned `capped_to_seconds: 50`. Through a direct HTTP entry in
    `~/.claude.json` registered for every folder, one `wait_send` lasted about 107 seconds and
    another about 406 seconds, neither capped. The session stayed blocked on each call; neither
    was cancelled or moved to the background. A message the user typed during a wait (seen with
    50-second waits) reached the session only when the wait returned. `claude -p` with
    `--disallowedTools "mcp__switchboard"` listed none of the 33 `mcp__switchboard__…` tools
    (normal permissions, Haiku).
  - **Which entry the Code tab uses, measured by the user.** With the direct entry under another
    name (`switchboard-direct`) beside the `mcp-remote` entry named `switchboard`, a session had
    both sets of tools, and waits through the direct one were not capped. With both entries
    named `switchboard`, `wait_send` with `timeout_seconds` 600 returned `capped_to_seconds: 50`.
    That session listed one server named `switchboard`, of kind `user` with transport `http`,
    connected, with 33 tools, but its own connection to Switchboard stayed idle while the bridge
    process carried each call (measured from connection byte counts). So for long waits in the
    Code tab, the desktop app's config must not hold an `mcp-remote` entry named `switchboard`.
  - **Result size through the direct entry, measured by the user.** `read_conversation` with no
    `max_chars` returned about 96,000 characters (an estimate, between 90,000 and 100,000) as the
    ordinary tool result, and the app did not save it to a file. The 50,000-character limit in
    the 2026-10-14 entry was measured through `mcp-remote` on Claude Code 2.1.295. The two runs
    differ in both the entry and the version, so they don't show which one changed the outcome.
    Either way, a Code tab session through the direct entry needs no `max_chars`.
  - **Stop during a wait: not measured.** The planned check of what the Stop button does while a
    wait runs was not made, and nothing here describes it. The wait hint's sentence about the
    desktop app rests on the measurements above: the session stayed blocked on single calls of
    about 107 and 406 seconds, and a typed message reached the session when a call returned
    (seen with 50-second waits).
  - **Claude Code, with Switchboard's flags (`--dangerously-skip-permissions`).** Probe servers
    in a scratch folder's `.mcp.json`. `--disallowedTools mcp__switchboard` hides the tools, but
    the server still starts (`initialize`, `tools/list`) and the model quoted a word from its
    instructions. `--settings '{"deniedMcpServers":[…]}'` with `{"serverName":"switchboard"}`
    or `{"serverUrl":"http://127.0.0.1:<port>/*"}` and its `localhost` form keeps the server
    from starting, on a turn, a resume, a fork (`--resume <parent> --session-id <new>
    --fork-session`), and `/context`. The URL patterns don't match a stdio entry whose
    arguments hold the URL (an `mcp-remote` bridge). A session that ran with the server keeps
    its instructions in its history, followed by a "removed" record.
  - **Codex.** `-c mcp_servers.<name>.enabled=false` keeps a server from starting, on `exec`,
    `exec resume`, and `exec … fork`. For a name with no entry, the run fails before any turn:
    "invalid transport in `mcp_servers.<name>`", exit 1. `-c` merges into the existing table:
    a `url` laid over a stdio entry fails with "url is not supported for stdio". Codex reads a
    project's `.codex/config.toml` files only in a trusted folder, from the project root (the
    nearest folder with `.git`; a `.git` directory must hold `HEAD`) down to the working folder,
    and only the working folder's file when there is no root. It also reads
    `/etc/codex/config.toml` below the user's file. It applies an admin's managed config
    (`/etc/codex/managed_config.toml`, or a macOS device-management profile) after `-c`. A server
    counts as required only while it is enabled. Sources: the 0.165.0 source (`config/src/loader/mod.rs`,
    `codex-mcp/src/connection_manager.rs`) and `codex mcp list --json` in a scratch
    `CODEX_HOME`. `codex mcp list` checks every HTTP server's sign-in status at once before it
    answers, which can mean waiting up to 5 seconds for OAuth discovery before each run
    (`cli/src/mcp_cmd.rs`, `rmcp-client/src/auth_status.rs`, `codex-mcp/src/mcp/auth.rs`).
  - **Antigravity.** No per-run way to keep a server out. `--settings
    '{"permissions":{"deny":["mcp(switchboard/*)"]}}'` refuses each call, but the server starts
    and its tools stay listed.
  - **What followed.** Settings registers Claude Code at user scope and Codex in
    `~/.codex/config.toml`. `mcp-remote` stays for Desktop's Chat tab, and its setup snippet
    names the entry `switchboard-chat`, so it never shares a name with the Claude Code entry.
    The Claude Code and Codex adapters turn off any server named `switchboard` or at the
    instance's address for each run (`crates/harness/src/own_mcp.rs`,
    `crates/harness/src/codex/own_server.rs`). The Claude Code adapter also turns off a server
    named `switchboard-chat`, which `claude mcp add-from-claude-desktop` would copy in under
    that name. For Codex they read only `/etc/codex/config.toml` and `$CODEX_HOME/config.toml`,
    which Codex loads on every run, so an override never repeats a transport Codex skipped; an
    entry only in a project's file stays on. Asking `codex mcp list` instead would add its
    sign-in checks before every run.
  - **After the change was installed, measured by the user.** With the direct entry at user
    scope under the name `switchboard` and no `mcp-remote` entry in the desktop app's config, a
    Code tab session's `wait_send` with `timeout_seconds` 600 on a 96-second turn returned in
    one call, with no `capped_to_seconds` and `seconds_since_ended` 0. The setup with a
    `switchboard-chat` entry beside the direct entry was not measured.
- **2026-12-10, Claude Code without a session (protocol 2026-07-28).** Versions: Claude Code
  2.1.337 and 2.1.289 (`claude -p`, Haiku) and Codex 0.174.0 against Switchboard's server on `rmcp` 3.13.0,
  offering protocol versions up to 2026-07-28. Measured with the live tests
  `live_claude_client_*` and `live_codex_client_*` in `desktop/src-tauri/src/mcp/tests.rs`,
  which print every HTTP exchange with the times its request arrived, its status went out,
  and its response ended.
  - **How Claude Code connects.** It sends `server/discover` at 2026-07-28. When that
    succeeds, it never sends `initialize`, never receives a session id, and opens no `GET`
    stream. Every POST carries the headers `MCP-Protocol-Version: 2026-07-28` and
    `Mcp-Method` (and `Mcp-Name` on `tools/call`), and a `_meta` holding
    `io.modelcontextprotocol/protocolVersion`, `clientInfo`, `clientCapabilities`,
    `claudecode/toolUseId`, and an integer `progressToken`. Against a server that offers
    only 2025-11-25 and earlier, `server/discover` gets 400 and Claude Code falls back to
    `initialize` at 2025-11-25 with a session.
  - **A long call whose first message comes late.** `rmcp` sends the HTTP status of a reply
    without a session only with the call's first message. A 65-second `wait_send` whose first
    progress notification was due at 60 seconds never received a status: Claude Code dropped
    the request 60.0 seconds after sending it, and its tool result read "Error: The operation
    timed out." (two runs). These runs don't separate a limit on the status from a limit on
    any silence, because once the status is out the server's 15-second SSE pings satisfy
    either.
  - **A long call with progress from its start.** With the first progress notification sent
    when the wait started (the schedule tried before the final one below), the status went out
    within a millisecond, and a 65-second and a 330-second `wait_send` both returned their
    result, with progress at 0 seconds and every 60 after. A call without a session therefore outlives the 300-second silence limit of E2 and
    E3 the way a call in a session does.
  - **Interrupt.** SIGINT to `claude -p` during a wait closed that call's connection, with no
    `notifications/cancelled` and no `DELETE`, and the call ended on the server within 4 ms.
    With a session, Claude Code 2.1.337 sends `notifications/cancelled` instead.
  - **Exit.** Claude Code sends nothing when it exits, with a session or without one.
  - **Claude Code 2.1.289.** Run with the same live tests, from the npm package
    `@anthropic-ai/claude-code-darwin-arm64@2.1.289` placed first on `PATH`. It connects the way
    2.1.337 does: `server/discover` at 2026-07-28, then every request without a session and with
    a `_meta` that `rmcp` accepts as complete, so every call got 200. On interrupt it closed the
    call's connection before the status went out, and the call ended on the server. 2.1.289 is
    the oldest version tested without a session.
  - **A notification after the result.** In the 2.1.289 run, a 65-second `wait_send` whose
    progress was due at 5 and 65 seconds sent its second notification after its result,
    because the server sent each notification from a separate task and the tick at 65 seconds
    fired as the wait ended. The server now sends each notification before the wait goes on.
  - **Codex.** Codex 0.174.0 does not offer 2026-07-28. With the server offering it, Codex
    sent `initialize` at 2025-06-18, received a session, opened a `GET` stream, and sent
    `DELETE` when it exited.
  - **The final schedule, live.** With the first notification 5 seconds into the call and each
    sent before the wait goes on, the last runs of `live_claude_client_*` (Claude Code 2.1.337)
    and `live_codex_client_*` (Codex 0.174.0) passed. Claude Code, without a session, received
    the 65-second `wait_send`'s HTTP status 5.0 seconds after its request, then progress 1,
    progress 2 at 65 seconds, and the result last. Codex, in its session, received the status
    at once, then progress 1, progress 2, and the result. A `list_projects` that finished in
    milliseconds sent no progress to either client. On interrupt, Claude Code closed the call's
    connection 2 seconds into the wait, before its status, and the call ended on the server;
    Codex sent `notifications/cancelled`, the call ended within 1 ms, and Codex sent `DELETE`.
  - **What followed.** The server offers protocol versions up to 2026-07-28. A kept-alive call
    fires its first progress notification 5 seconds in, so a call that finishes sooner sends
    none, then one every 60 seconds, and sends each before the call's result
    (`desktop/src-tauri/src/ops/wait.rs`). A `list_projects` or `list_agents` call with a progress
    token runs under the same budget, because its busy checks wait on any agent still starting
    a turn; without a token it runs to its end, with no deadline.
