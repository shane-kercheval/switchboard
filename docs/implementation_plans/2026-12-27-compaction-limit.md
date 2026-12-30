# A compaction limit for each Claude Code and Codex agent

**This document proposes a compaction limit setting for each Claude Code and Codex agent, in the window and in the MCP tools, and a context gauge that divides by that limit. Today a Sonnet 5.6 agent's gauge reads `350k / 1M 35%`, although Claude Code compacts its conversation at about 367,000 tokens. A Claude agent would start on a 1M limit, so Claude Code would compact at about 967,000 tokens and that reading would be right. A longer conversation uses more of the plan's allowance on each turn. A size picked under "Auto-compact at" in Claude's desktop app, or with `/autocompact`, would no longer apply to Switchboard's agents, except to one on Auto with no model set.**

---

A harness compacts a conversation when the conversation's current size nears the harness's compaction limit: it replaces the older messages with a summary. The current size is the number of tokens in the conversation now, which is the first number on the gauge, `350k` in `350k / 400k`. The limit is not the model's context window, which is the most the model can hold. For Claude's current models the context window is 1,000,000 tokens, and Claude Code's own limit, called Auto, is 400,000. Claude Code compacts 33,000 tokens before the limit, so at about 367,000 tokens on Auto.

A person can change that limit by picking a size in the "Auto-compact at" menu of Claude's desktop app, or by running `/autocompact <size>` in Claude Code. The pick applies to the conversation it is made in, and Claude Code also writes it to `~/.claude/settings.json` under the model in use (`modelSettings.<model id>.autoCompactWindow`). Other open conversations keep the limit they started with, which is why each desktop conversation shows its own limit. Every Claude Code process that starts afterwards on that model uses the written size, which this document calls the limit saved in Claude Code.

Three things go wrong today:

- The gauge on a Claude agent's card divides the conversation's current size by the context window, so it does not show how close Claude Code is to compacting the conversation. An orchestrating agent reads the same figure over MCP to decide when to compact an agent between tasks.
- The limit cannot be set in Switchboard.
- Switchboard starts a new Claude Code process for each turn, so a size picked in one Claude desktop conversation becomes the limit of every Switchboard agent on that model from its next turn.

The setting and the gauge proposed in the first paragraph fix the first two. To fix the third, Switchboard would pass each Claude agent's limit to Claude Code on every turn, so the limit saved in Claude Code would no longer apply, except to an agent on Auto with no model set.

The measurements behind the figures below are in [`docs/harness-behavior.md` §3.3](../harness-behavior.md#33-model-selection--can-we-set-the-model-on-a-turn).

## What the gauge would show

In each row the conversation's current size is 350,000 tokens.

| Agent | Compaction limit | Gauge today | Gauge with this change |
| --- | --- | --- | --- |
| A Claude agent on Sonnet 5.6 | 1M, the default | `350k / 1M 35%` | `350k / 1M 35%` |
| The same agent | Auto, which is 400K today, picked in Switchboard | A limit cannot be picked today. | `350k / 400k 88%` |
| A Codex agent on GPT-6.2 Sol | Auto, the default, which is 475K for this model | `350k / 475k 74%` | `350k / 475k 74%` |
| The same agent | 828K, picked in Switchboard | A limit cannot be picked today. | `350k / 828k 42%`, once a turn has run with that limit |

A Claude agent's gauge would divide the conversation's current size by the agent's compaction limit. Its context breakdown would stay as Claude Code reports it, so for an agent on Auto it can show a different total than the gauge. A Codex agent's gauge would stay as it is today: it divides by the window Codex last reported for the agent, so after a change of limit or model it shows the new number once a turn or a compaction has run with it. The gauge, which has no tooltip today, would gain one that names both numbers, such as "350k tokens in the conversation, of a 400K compaction limit".

A harness compacts before the gauge reaches 100%: Claude Code when it reads 92% on a 400K limit, and Codex when it reads about 95%.

## The setting

The field, labelled "Compaction limit", would sit below "Reasoning Effort" in three places: the add-agent form, above "Agent name"; an agent's "Model settings" dialog; and Agent Defaults in Settings, where it sets the limit a new agent starts with. Help text under it would read, with the harness's name: "When the conversation nears this size, Claude Code replaces its older messages with a summary. A higher limit uses more of your plan. Auto is Claude Code's own limit." An agent's card would also have a dropdown for the limit, after the model and effort dropdowns. It would show the limit in effect, such as "1M" or "Auto", and open a menu of every option that fits the agent's model, where a pick is saved at once. An Antigravity agent would have neither, because Antigravity's CLI has no option for a compaction limit.

The field makes the add-agent form taller than the app's default window. In the add-agent dialog the fields would scroll, and a row with Cancel and "Create agent", or "Attach agent" for an existing session, would stay in view below them. When a problem with the name disables the second button, the row would give the reason. The page that shows the same form in a project with no agents would grow with it and scroll.

A Claude agent's options would be Auto, 300K, 400K, 500K and 1M, and a Codex agent's Auto, 475K and 828K. An option is offered in the window, and accepted over MCP, only if it is no larger than the model's context window:

- Every model on the Claude and Codex pickers' own lists accepts every option of its harness.
- Opus 4.6, Sonnet 4.6 and Haiku 4.5 have a 200K context window. The picker's own list holds none of them, so an agent gets one only when its model id is set over MCP, and the id then stays among that agent's quick choices. For such an agent the only option would be Auto, which would read "Auto (200K)", and its card would show "Auto" with no menu.
- For a model id that Switchboard's model tables do not list, Switchboard would check nothing, as it does today for such a model's effort: every option would be offered, Auto would show no number, and the gauge would divide by the window the harness reports, as it does today, except that a Claude agent's gauge would divide by its size when that is smaller.

Auto's number would come from Switchboard's model tables, which today hold each model's id and effort levels and would also hold its context window and Auto limit: 400K for a Claude model with a 1M context window, 200K for one with a 200K window, and for a Codex model the default its gauge shows today, 258K or 475K. The option's label, the gauge of a Claude agent on Auto, the checks in the table of situations, and the MCP tool descriptions would use that number, and Agent Defaults would show the number for the default model picked there. Live tests would run Claude Code's `/context` command in conversations that are not saved, read Codex's catalog, and fail when a table's number differs, as `live_claude_model_table_matches_the_cli_model_list` and `live_codex_model_table_matches_the_cli_model_list` do today for the model lists.

**A Claude agent's default would be 1M**, for existing agents after the update and for new agents until someone changes Agent Defaults, because Switchboard's agents run long conversations that the person or an orchestrating agent compacts at good stopping points. **A Codex agent's default would be Auto.** For Codex, a limit sets the window that Codex runs the model with, because Codex has no separate compaction limit: it compacts the conversation near the end of that window. OpenAI's API prices a request above 272,000 input tokens at higher rates, and for a ChatGPT subscription OpenAI says that work carrying more context can use more of the included allowance. "475K" and "828K" are what a Codex gauge shows for windows of 500,000 and 872,000 tokens.

An agent whose limit does not fit its model would go to Auto. That covers a change to a model with a smaller context window, and the 1M default on one of those 200K models.

What Switchboard passes on Auto differs by harness:

- **Claude Code**: on every turn, Switchboard would tell Claude Code to use Auto, the limit Anthropic sets for each model, without naming a number, so Claude Code compacts by Anthropic's current Auto, except for an agent with no model set, which on Auto uses the size saved in Claude Code for the model it runs, if one exists. The option would read "Auto (400K)", as in Claude's own menu.
- **Codex**: Switchboard would pass no limit, as today, so Codex would use its own default for the model, which is 475K for GPT-6.2 Sol, and the option would read "Auto (475K)". When the person's `~/.codex/config.toml`, or a trusted project's `.codex/config.toml`, sets `model_context_window`, Codex uses that window and the label still shows the model's default.

With any other option, Switchboard would pass that limit to the harness on every turn of that agent, and would write nothing to the harness's settings files. So 475K picked on GPT-6.2 Sol would hold when the person's Codex config or a later Codex version sets another window, where Auto would follow that window.

**A higher limit lets a conversation grow larger, and each turn of a larger conversation uses more of the plan's allowance.** How much more has not been measured.

A change of limit would take effect as a change of model or effort does today, which the "Model settings" dialog states: "The active configuration applies to new messages. Already queued messages keep their original configuration."

## What would happen in these situations

| When | What would happen |
| --- | --- |
| Someone picks a limit that is not larger than the conversation's current size, such as 300K when the current size is 320,000 tokens. | The limit could not be picked, unless it is the one the agent already has, because picking that one changes nothing. In the "Model settings" dialog and in the menu on the agent's card, the option would be greyed out and labelled "Would compact now", as in Claude's own menu. The label states the reason and is not a button. Over MCP, the request would return an error. The dialog and the error would both give the conversation's current size and the lowest limit that can be picked now, and the error would also say that nothing changed. On the card, the option's tooltip would give the current size. Auto follows the same rule with its number from the table, so to move such an agent to Auto, a person compacts it first. Otherwise a change of setting would cause a compaction nobody asked for. |
| Someone switches an agent to a model whose limit is not larger than the conversation's current size, such as a Codex agent on Auto switched from GPT-6.2 Sol to GPT-6.3 Astra, whose Auto limit is 258K, at a current size of 400,000 tokens. | The switch would stay allowed, as it is today. Before it takes effect, the window would say that the harness may compact the conversation on the next message sent to the agent, where the model control on the agent's card says today that a switch will change the effort: after the model's name, in the control's tooltip or in its menu. The "Model settings" dialog would say the same when a change there moves the agent to such a model. Over MCP, the result of `set_agent_model_and_effort` would carry the same warning when Switchboard holds a size for the agent, and none when it holds no size, such as after a restart until `list_agents` has read it. After the switch, the option would read "Auto (258K)". That Codex compacts before its next reply was not probed. |
| Someone forks an agent. | The fork would start with the limit setting of the agent it was forked from. |
| Someone continues an agent's conversation in a terminal, with the command Switchboard shows under "Resume in terminal". | Today that command passes no model or effort. For a Claude agent and for a Codex agent, it would pass the agent's limit when the setting is not Auto, because neither harness stores a limit with a conversation, and would pass nothing about the limit when the setting is Auto. For a Claude agent on Auto, the terminal session would then use the limit saved in Claude Code for that model, or Claude Code's own Auto when none is saved, so it can compact at a different point than the agent does in Switchboard. A terminal session of each harness was run with a limit passed and used it. Codex's would also show a warning that it runs without its shared background server. |

## The MCP tools

`create_agent` and `set_agent_model_and_effort` would take a `compaction_limit`: `auto`, `300k`, `400k`, `500k` or `1m` for a Claude agent, and `auto`, `475k` or `828k` for a Codex agent. Each agent in `list_agents` would show the setting in effect by the same name, which is `auto` while the agent's model cannot take its saved size. An omitted or null value follows each tool's rule for model and effort today: `create_agent` takes the limit from Agent Defaults, and `set_agent_model_and_effort` keeps the agent's limit when the value is omitted and sets Auto when it is null. A blank string sets Auto in both, because null on a change and a blank string leave the choice to the harness. For an Antigravity agent, a name would be refused, and an omitted, null or blank value would change nothing.

`list_agents`, `read_latest_reply`, `wait_send`, `wait_any_send` and `wait_agent` return a `context` object for an agent. Today it holds `used_tokens`, `window_tokens`, and `fraction`, which is `used_tokens` divided by `window_tokens`. It would hold these fields, shown here for the Sonnet agent on Auto in the gauge table:

```json
"context": {
  "used_tokens": 350000,
  "window_tokens": 1000000,
  "window_fraction": 0.35,
  "compaction_limit_tokens": 400000,
  "compaction_limit_fraction": 0.875
}
```

`used_tokens` and `window_tokens` would be unchanged. `window_fraction` would be today's `fraction` under a new name, which says what it is a share of now that `context` holds two shares. `compaction_limit_tokens` would be the agent's compaction limit, with Auto's number from the table, and `compaction_limit_fraction` the share of it in use. That share is the number the sidebar gauge shows, and the one a caller should use to decide when to compact an agent.

`fraction` would be removed, so a caller that reads `fraction` by name would find no such field. For a Codex agent, `compaction_limit_tokens` would be the window Codex last reported for the agent, as on its gauge, so it always equals `window_tokens`.

The tool descriptions would say that each harness compacts a little before `compaction_limit_fraction` reaches 1. They would say that Settings hold `1m` for a Claude agent and `auto` for a Codex agent unless changed, how large `auto` is on each model the tables list, and that Auto is Claude Code's own lower limit, which uses less of the plan. For Codex they would describe 828K as the largest available limit, for a caller that wants more room between its own compactions, and say that it uses more of the plan's allowance.

## What would stay inexact

- **A table's Auto number can be out of date.** From the day Anthropic or OpenAI changes a model's Auto until a Switchboard release updates the table, the option's label, the MCP tool descriptions, and the gauge of a Claude agent on Auto would show the old number, while the harness compacts by the new one.
- **A limit just above the conversation's current size can be picked, and the harness can then compact the conversation on the next message**, because a harness compacts a little before its limit.
- **On a model with a 1M context window, Claude Code raises Auto's limit for a conversation whose system prompt, tools and instruction files exceed about 180,000 tokens.** The gauge of a Claude agent on Auto would still divide by the table's number, so it would read too high for such a conversation.
- **`CLAUDE_CODE_AUTO_COMPACT_WINDOW` overrides the limit Switchboard passes.** It is an environment variable that Claude Code reads, and Switchboard would not work around it. While it is set, a Claude agent's gauge would divide by the wrong limit, and `docs/limitations.md` would say so.
- **`model_auto_compact_token_limit` in a person's Codex config can make Codex compact earlier than the gauge shows.** `docs/limitations.md` would say so.

## What happens when someone updates

This section can be read on its own. Until the update, a Claude agent in Switchboard uses the limit saved in Claude Code: the size the person last picked for that agent's model under "Auto-compact at" in Claude's desktop app, or with `/autocompact`, or Claude Code's own limit, Auto (400K), for a model they never picked a size for. Claude Code compacts the conversation, replacing its older messages with a summary, 33,000 tokens before the limit. After the update, every Claude agent would be on 1M, or on Auto when its model is Opus 4.6, Sonnet 4.6 or Haiku 4.5, which have a 200K context window. The limit saved in Claude Code would no longer apply, except to an agent on Auto with no model set.

### Who notices a change

- A Claude agent on a model with a 1M context window that the person never picked a size for in Claude: Claude Code would stop compacting its conversation at about 367,000 tokens and would let it grow to about 967,000. The update itself compacts nothing, so no detail is lost. Each turn of a conversation past 400K uses more of the person's plan. To go back, they pick Auto on the agent's card or in its "Model settings", and in Agent Defaults for new agents. Auto can be picked only while the conversation is smaller than Auto's limit, so a larger one is compacted first.
- A Claude agent on a model the person picked 1M for in Claude: no change.
- A Claude agent on a model the person picked another size for in Claude: it would go to 1M.
- A Claude agent on Opus 4.6, Sonnet 4.6 or Haiku 4.5: it would be on Auto, which is 200K for these models.
- Codex and Antigravity agents: no change.

### What the release notes would say

> **Switchboard's Claude agents now use a 1M compaction limit, and each agent has its own setting.**
>
> Claude Code compacts a conversation, replacing its older messages with a summary, when the conversation nears a limit. Until this version, Switchboard's Claude agents used Claude Code's own limit of 400K, or the size you picked under "Auto-compact at" in Claude's desktop app or with `/autocompact`. That size no longer applies to Switchboard's agents: each agent now has a compaction limit that you set from its card, which starts at 1M for a Claude agent.
>
> If you never picked a size in Claude, your agents' conversations can now grow to about 967K tokens before Claude Code compacts them, where it compacted them at about 367K. Each turn of a conversation past 400K uses more of your plan. To go back, pick Auto from the limit menu on an agent's card, and under Agent Defaults in Settings for new agents. Codex agents are unchanged.
>
> If you call Switchboard's MCP tools from a script: in the `context` object, `fraction` is now `window_fraction`, and `compaction_limit_tokens` and `compaction_limit_fraction` are new.

GitHub generates a release's notes from the titles of the merged pull requests, so they would hold only this change's title. The pull request's description would hold the text above, and the maintainer would paste it into the release's description: check "Keep as draft" in the release form, edit the draft, and publish (step 4 of "Test a release before users get it" in `RELEASING.md`). The app's Update button does not show the notes. A person sees them on the release's page, which Settings links to.

This change would also rewrite the Claude compaction entry in `docs/limitations.md`, which today tells people to run `/autocompact 1M` in a terminal to get the full 1M.

---

# Implementation plan

> Treat the implementation details as working assumptions. The decisions below identify what the approver agreed to and what remains open.

Everything above this heading is the alignment text, "A compaction limit for each Claude Code and Codex agent". The user approved the proposal it makes, and its statements match what this change built. The orchestrating agent, which works for the user, briefed this plan, and two reviewing agents checked it against the code. Ask the orchestrating agent before you depart from a statement in the alignment text or from a decision marked "user" below.

A decision marked "orchestrator" or "plan" is a working assumption. Challenge one only with evidence the discussion did not have, such as something in the code, a test result or an outside requirement, that makes the assumption wrong or forces a workaround. Report what you found, why it matters and what you would do instead, and wait for an answer. Do not build around it.

The whole change is one pull request. Each milestone is one or more commits, and each commit passes the parts of `make check` that cover the files it changes.

## Terms

| Term | Meaning |
| --- | --- |
| Limit setting | The value saved for an agent: `auto`, `300k`, `400k`, `500k` or `1m` for Claude Code, and `auto`, `475k` or `828k` for Codex. The MCP tools use the same names. |
| Effective setting | The agent's limit setting, or `auto` while that setting does not fit the agent's model or is a name the harness's table does not hold. The saved setting is never rewritten to match. One function in each language gives the effective setting. Every reader of an agent's setting and every path that starts a harness process uses that function. |
| Limit in tokens | The number of tokens a limit setting stands for, which a Claude agent's gauge divides by. For a size it is the option's token count. For `auto` it is the Auto number that Switchboard's table holds for the agent's model, and it is unknown when the model is not listed. |
| Listed model | A model id that appears as a `value` in the harness's model table, compared as written. An agent with no model set is not on a listed model, and neither is a Claude id that ends in `[1m]`. |
| Current size | The number of tokens in the conversation after the agent's newest finished turn that recorded its token usage, or after a newer compaction that recorded the size, whether or not a window was reported with it. It is the gauge's first number: `usedTokens` in the window and `used_tokens` over MCP. |
| Fits | A limit setting fits a model when the model is not listed, when the setting is `auto`, or when the option's token count is no larger than the model's context window. |

## Decisions

### The user's, beyond the alignment text

- Switchboard runs no command to read a limit while the app is open. Auto's number comes from the model tables.
- The window's text and the tool descriptions state no figure for where compaction starts. They say only that a harness compacts a little before the limit. The release notes give approximate figures, and `docs/harness-behavior.md` records the measured ones.
- The rule that a limit must be larger than the current size compares those two numbers and uses no figure for how early a harness compacts.
- A gauge whose reading would be above 100% stays hidden.
- An agent's card has a compaction limit dropdown after the effort dropdown, for Claude Code and Codex. It lists every option that fits the agent's model instead of a set of quick choices, and shows a label with no menu when only Auto fits. A pick is saved at once and applies to messages sent after it. The user decided this after trying a debug build with Milestones 1 to 6.
- Where two ways to build something exist, choose the one with less mechanism. For a rare case, add an entry to `docs/limitations.md` and build nothing.
- An older Switchboard installed after this update loses each agent's compaction limit when it saves the agent's project, and `docs/limitations.md` says so. The setting stays on the agent's record, because the in-app updater only moves forward and no conversation is lost.
- The compaction limit needs Claude Code 2.1.358 or later, and `docs/limitations.md` says so. The adapter checks no version, because 2.1.358 is the only release on which the flag and the per-model `"auto"` were run.

### The orchestrator's

- The MCP value names, and the rule for an omitted or null value.
- A model that is not listed is passed through unchecked.
- For a Codex agent, `compaction_limit_tokens` is the window Codex last reported for the agent.
- The wording of the help text, the gauge tooltip, the refusal, the warning and the tool descriptions. The strings in this plan are drafts of that wording.
- No migration copies a size saved in Claude Code into Switchboard.
- A Claude agent's context breakdown stays as Claude Code reports it.
- Claude's Auto is passed under the agent's own model only. An agent with no model set passes nothing on Auto.
- `codex exec fork` passes no window.
- The current-size check uses the conversation's token count, which stays available when no window was reported. A model-only switch never waits on a read of the session file.
- A changed limit is checked again on Save in the dialog, and inside the registry update over MCP. A model-only edit in the dialog skips that check and shows the model control's warning.
- One function gives an agent's effective setting. On a listed model a Claude agent's gauge uses the table, and it uses the reported window only on a model that is not listed. A Codex agent's gauge uses the window Codex reported. With no reported window there is no gauge, as today.
- Switchboard never rewrites a saved setting that the agent's model cannot take. The agent is on Auto while it is on that model, and has its size again on a model that fits it.
- The collapsed Agent Defaults summary stays `model · effort`.
- A limit change that finds the session file still being read returns an error of its own, which says nothing changed and to call again and has the wire code `TimedOut` has.
- Tests are sized to the risk, and none is added whose result nothing can observe.

### This plan's

| # | Decision | Reason |
| --- | --- | --- |
| P1 | The setting is saved as the option's name in a `compaction_limit` field on the agent's record, and it is a third member of `AgentSelection` in Rust and TypeScript. | Create, partial update, fork inheritance, the queued-send snapshot and Agent Defaults already carry that type. |
| P2 | A record without the field reads as the harness's built-in default, `1m` for Claude Code and `auto` for Codex. Nothing is rewritten at upgrade. | Existing Claude agents must be on 1M without a migration. |
| P3 | Claude Code takes a size as `--autocompact <tokens>`, and Auto as a per-model `"auto"` in the one `--settings` object, under the agent's own model string. | A top-level `"auto"` does not override a size saved per model (read on 2026-12-28). |
| P4 | Every MCP reply that carries an agent's record reports the agent's effective setting as `compaction_limit`. | A caller would otherwise read one setting from `list_agents` and another from the reply to its own change. |
| P5 | On a model that is not listed, a Claude gauge divides by a size, or by the reported window when that is smaller. | A 200K model that is not listed, on the 1M default, would otherwise read 15% where it reads 75% today. |
| P6 | On Auto with a model that is not listed, the option reads "Auto", the gauge divides by the reported window, and `compaction_limit_tokens` equals `window_tokens`. | `compaction_limit_fraction` is defined as the gauge's number. |
| P7 | When the current size is above the limit and not above the context window, `context` is reported with `compaction_limit_fraction` above 1, and the gauge is hidden. | A caller that compares the fraction with a threshold has to receive the state in which compaction is due. |
| P8 | A Claude id that ends in `[1m]` is not a listed model for windows. | `claude-sonnet-4-6[1m]` reported a 1,000,000 window where `claude-sonnet-4-6` has 200,000. |
| P9 | An attached session takes the built-in default, not the Agent Defaults limit. | Attach takes no model or effort from Agent Defaults today. |
| P10 | The current-size rule is enforced on the agent's card, in the "Model settings" dialog and in the MCP tool, not in the write path they share. | Effort validity is split the same way today. |
| P11 | For a limit change, the MCP tool gets the current size from what Switchboard holds. When nothing has reported for the agent since launch, it starts or joins one read of the session file, as `list_agents` does, and waits up to `CONTEXT_READ_WAIT`. | The rule cannot be applied without the size. |
| P12 | The model-switch warning says that the harness "may replace older messages with a summary", not that it will. | Whether either harness compacts on the next message after such a switch is not probed. |
| P13 | A manual Codex compaction passes the window in `thread/resume`'s `config`, beside the effort. | The compaction is a turn that Codex records with the settings it resumed with. |
| P14 | Each opening of "Resume in terminal" fetches the agent's command, and the dialog offers no command until that fetch succeeds. | The sidebar stops fetching for an agent once it has the agent's session file or command, so the command it keeps can name an old limit. |
| P15 | The Codex table holds usable-window numbers, which are what the gauge shows, and each Codex size also holds the raw `model_context_window` that Switchboard passes. | 475K and 828K are 95% of 500,000 and 872,000. |
| P16 | The option for the effective setting the agent had when the dialog opened is never greyed out. | It is not being picked. |
| P17 | For an Antigravity agent, an omitted, null or blank `compaction_limit` changes nothing, and a name is refused. | Antigravity has no setting for null or blank to reset. |
| P18 | When Auto and a size have the same number, a refusal names the size as the lowest limit. | A size's number does not change with the model. |
| P19 | In the dialog, an agent whose saved size its model cannot take cannot be given an explicit Auto: the field already shows Auto, its only option. `set_agent_model_and_effort` can set it. | It takes an agent on one of the four 200K Claude models with a saved size. |

## Facts this plan relies on

### Verified on 2026-12-28

Claude Code 2.1.358 and Codex 0.177.3. Each Claude read was `claude -p "/context" --no-session-persistence` in an empty scratch folder and sent no prompt to a model. A read in an empty session reported `total_cost_usd` 0 and `duration_api_ms` 0. Reads marked "edited copy" resumed a copy of a small session whose recorded size was edited, as `docs/harness-behavior.md` §3.3 describes, and each reported the copied session's earlier cost, the same figure on every read. `~/.claude/settings.json` on the machine saves 1,000,000 for `claude-opus-5-6`, `claude-opus-5-5` and `claude-fable-5-2`.

| What was run | What it reported |
| --- | --- |
| `--model opus` with `--settings` holding `deniedMcpServers` and `modelSettings.opus.autoCompactWindow: "auto"` in one object | 400,000 |
| `--model opus --settings '{"autoCompactWindow":"auto"}'` | 1,000,000 |
| No `--model`, with nothing passed, with the top-level `"auto"`, and with `modelSettings.default` | 1,000,000 each, on `claude-fable-5-2` |
| No `--model`, with `"auto"` under every alias and id in `claudeCodeModels.json` and the deny list, 1,049 bytes | 400,000 |
| `--model claude-sonnet-4-6` with the same object | 200,000 |
| `--model 'opus[1m]'` with nothing passed, with the same object, and with its own key | 1,000,000, then 400,000 and 400,000 |
| `--model 'claude-sonnet-4-6[1m]'` with the same object | 1,000,000 |
| `--model opus --autocompact 300000` | 300,000 |
| `--model sonnet --autocompact 1000000` with the deny list in `--settings` | 1,000,000 |
| A folder whose `.claude/settings.local.json` saves 300,000 for `claude-haiku-5-5`, with `--settings` holding only `maxEffortLevel` under the same id | 300,000, so per-model objects merge key by key |
| Edited copy at about 307,600 tokens, Haiku 5.5 and Opus 5.6, with the per-model `"auto"` | 1,000,000 |
| The same copy with `--autocompact 500000` | 500,000 |
| Edited copy at about 157,600 tokens with the per-model `"auto"` | 400,000 on Haiku 5.5 and on Opus 5.6 |
| `codex resume <id> --cd . -c model_context_window=500000` with no terminal attached | "stdin is not a terminal", where `-c not_a_real_key=1` is refused first with "unknown configuration field" |
| A search of the Claude Code 2.1.234 binary from npm, not run | It contains `--autocompact <auto\|tokens>` |

These were run with the code this plan builds:

| What was run | What it showed |
| --- | --- |
| `live_claude_model_table_matches_the_cli_context_windows`, on every alias and id in `claudeCodeModels.json` | Auto is 400,000 for each of the twelve ids with a 1,000,000 window and for the four aliases, and 200,000 for the four ids with a 200,000 window. |
| `live_codex_model_table_matches_the_cli_model_list` | Every window, Auto number and size in `codexModels.json` agrees with `codex debug models`. |
| `live_claude_compaction_limit_sets_the_window_claude_reports`: one Haiku 5.5 turn in a folder that saves 1,000,000 for the model | `/context` then reported 500,000 with the agent on `500k` and 400,000 on `auto`. |
| `live_codex_compaction_limit_sets_the_window_codex_records`: three turns of one GPT-6 Luna thread, on `475k`, `828k` and `auto` | Codex recorded 475,000, 828,400 and 258,400. |
| `live_codex_compact_succeeds_and_the_conversation_continues`: a turn on `475k`, then a manual compaction on `828k` | The compaction reported 828,400, so it runs with the window passed in `thread/resume`'s `config`. |
| The resume command built for a GPT-6 Luna agent on `828k`, run in a pseudo-terminal on a thread whose first turn had recorded 258,400 | The next turn's `task_started` recorded 828,400. Codex's status line showed 258K until that turn ran. |
| The resume command built for a Haiku 5.5 agent, run in a pseudo-terminal in a folder that saves 1,000,000 for the model | `/context` reported 500k with the command for `500k`, and 1m with the command for `auto`, which holds no `--autocompact`. |
| The gauge row with its widest reading, `500k / 500k 100%`, in WebKit | At the default sidebar width, 280px, the "Context" label is whole. At the minimum, 200px, 39 of its 41px are clipped. |

### Read in the code and the changelog

- **What an older Switchboard does with the setting.** It ignores `compaction_limit` when it reads an agent's record. It drops the key from every agent in a project the next time it rewrites that project's `registry.jsonl`: on a rename, a reorder, a removal, a model or effort change, or the first turn of a Codex or Antigravity agent, which saves that agent's session id. After the next update those agents read as the built-in default. Agent Defaults survive, because `preferences::save` keeps keys it does not know.
- **What each Claude Code release is known to support.** The 2.1.234 binary, released 2026-08-17, contains the flag. The changelog says `/autocompact` began saving the window per model in 2.1.288, which a per-model `"auto"` relies on, and that Auto became about 400,000 on most 1M models in 2.1.334. Only 2.1.358 was run. The first release with the flag was not established.
- **Switchboard holds no minimum version for a CLI.** It compares an installed version with nothing, except to leave `--trust` off for Codex older than 0.169.0 and to refuse the Antigravity usage read below 1.5.22. A plan to record a minimum for each CLI in the model tables is on the branch `cli-minimum-versions` and is not built.

### Not verified

| Claim | What would verify it |
| --- | --- |
| A harness compacts on the next message after a switch to a model whose limit is below the current size. | One turn on GPT-6.3 Astra in a thread above 258,400 tokens that ran on GPT-6.2 Sol. It sends a prompt, so ask the orchestrating agent first. |
| A Claude Code older than 2.1.288, the release that began saving the window per model, ignores a per-model `"auto"`. | Not planned. `docs/limitations.md` states 2.1.358 or later. |

## Milestone 1. The tables and the saved setting

### Goal and outcome

Switchboard's model tables hold each model's context window and Auto limit and each harness's limit options, and every Claude Code and Codex agent has a saved limit setting. No harness receives the limit yet, and no form shows it.

- An existing Claude agent reads as `1m` and an existing Codex agent as `auto`, with no file rewritten at upgrade.
- A new agent takes its limit from Agent Defaults, which start at `1m` for Claude Code and `auto` for Codex. A fork copies its source's setting. An attached session takes the built-in default.
- One function in each language gives an agent's effective setting: the saved setting, or `auto` while the agent's model cannot take it. No saved setting is rewritten.
- A live test fails when a table's context window or Auto number differs from what the CLI reports.

### Implementation outline

1. **The tables.** `desktop/src/lib/claudeCodeModels.json` and `codexModels.json` are read by the window and, through `crates/harness/src/model_list.rs`, by Rust. Add the fields below to both. A Claude alias row (one with `target`) takes its target's numbers, as it takes its target's efforts today.

   ```json
   "compaction_limits": [
     { "value": "475k", "label": "475K", "tokens": 475000, "model_context_window": 500000 },
     { "value": "828k", "label": "828K", "tokens": 828400, "model_context_window": 872000 }
   ],
   "models": [
     { "value": "gpt-6.2-sol", "label": "GPT-6.2 Sol", "efforts": ["..."],
       "context_window": 828400, "auto_compaction_limit": 475000 }
   ]
   ```

   Claude's options are `300k`, `400k`, `500k` and `1m` with `tokens` 300000, 400000, 500000 and 1000000, and no `model_context_window`. Its numbers go on the pinned rows in `left_out`: 1,000,000 and 400,000 for the twelve ids that §3.3 lists with a 1,000,000 window, and 200,000 and 200,000 for `claude-opus-4-6`, `claude-sonnet-4-6`, `claude-haiku-4-5` and `claude-haiku-4-5-20251001`. Every Codex row, in `models` and `left_out`, has `context_window` 828400. `auto_compaction_limit` is 475000 for `gpt-6.2-sol`, `gpt-6.1-terra` and `gpt-6.1-sol`, and 258400 for the other six. `auto` is not a row: it is always an option.

2. **The lookups, once in each language.** Rust in `model_list.rs` and TypeScript in `desktop/src/lib/compactionLimit.ts` each answer four questions from the tables, by the definitions under "Terms": which options fit a model, what an agent's effective setting is, what a setting's limit in tokens is for a model, and what a model's Auto number is. Both copies run the cases in a new `desktop/tests/fixtures/compaction-limit.json`, as both copies of the gauge rule run `context-occupancy.json` today. Every later milestone calls these and adds no second copy of a rule.

3. **Core** (`crates/core`). `AgentSelection` and `AgentRecord` gain `compaction_limit: Option<String>`. `AgentRecord` is read through `AgentRecordWire`, so the field goes there too, and both of its branches, the current shape and the legacy `profiles` shape, fill it. `HarnessKind` gains the built-in default: `1m` for Claude Code, `auto` for Codex, none for Antigravity. A harness with no default has no compaction limit. On read, a Claude Code or Codex record whose key is absent or null gets the built-in default, and a stored name is kept as written, whether or not a table holds it. On registration and on a selection write, a missing value becomes the built-in default. A value on an Antigravity agent is refused on write and fails `AgentRecord::validate` on read, as a model does on a harness without model selection. `SelectionAxis`, which names the refused axis, gains the limit as its third member. Core checks no name against the tables, because the tables are in the harness crate.

4. **The app layer.**
   - `create_agent_in_project_impl` and `update_agent_selection_impl` in `desktop/src-tauri/src/commands.rs` are the two places a selection is written. A name that is not one of the harness's options is refused with `InvalidArgument` naming the accepted values: a create in `create_agent_in_project_impl`, and a change in `SelectionChanges::apply`, which runs inside `update_agent_selection_impl`. A name the caller sends is trimmed and always checked, also when it is the one saved. A change that sends no limit keeps the saved name unchecked. Each saves a size as given, whether or not it fits the model.
   - `SelectionChanges` in `ops/change.rs` gains `compaction_limit`. For a harness with a compaction limit, absent keeps the saved setting, null or a blank string sets `auto`, and a name sets that name. `SelectionChanges` turns null and blank into `auto` itself, so core's built-in default never applies to a change. For a harness without one, absent, null and blank change nothing, and a name reaches core's refusal.
   - `ops::change::create_agent` builds its selection field by field, so it takes the limit from Agent Defaults in this milestone. Its MCP argument comes in Milestone 5.

5. **Agent Defaults** (`desktop/src-tauri/src/preferences.rs`). `AgentDefaults` gains `default_compaction_limit`, read through `AgentDefaultsWire` in both its current and its legacy branch. The built-in values come from the core default. `normalized()` replaces a value that is not one of the harness's options with the built-in value.

6. **The window's types, and every place that builds them.** `AgentSelection`, `AgentRecord`, `AgentSelectionChanges` and `Preferences["agent_defaults"]` in `desktop/src/lib/types.ts` gain the field. It is required everywhere but `AgentSelectionChanges`, which is `Partial<AgentSelection>`. `DEFAULT_AGENT_SELECTIONS`, `selectionForNewAgent` and `selectionChanges` in `agentSelection.ts` carry it. So does each place that builds one of these objects field by field:
   - `editSelection`, `editBaseline` and `selectionForAgent` in `Sidebar.svelte`, and the initial selection in `CreateAgentForm.svelte`.
   - `updateAgentDefault` and `defaultSelection` in `SettingsView.svelte`. `updateAgentDefault` writes each Agent Defaults field by name, so a save of any default would drop the limit if it did not carry it.
   - The fixtures `desktop/tests/browser/fixtures.ts` and `desktop/tests/fixtures/codex-luna-effort-default.json`.
   - The typed literals and exact comparisons in the tests, which `make check` type-checks and runs, such as the roster records in `Sidebar.test.ts` and the defaults that `agentSelection.test.ts` compares with `toEqual`.

   `desktop/src/lib/harnessDisplay.ts` gains the mirror of "this harness has a compaction limit", beside `SUPPORTS_EFFORT_SELECTION`. No form shows the field until Milestone 4.

7. **The table live tests**, in `crates/harness/tests/live.rs`. Neither sends a prompt.
   - `live_claude_model_table_matches_the_cli_context_windows`: for each alias and id in the Claude table, run `/context` twice in an unsaved session in an empty temporary folder. The first read passes `--settings` with a per-model `"auto"` for that id and must report the table's `auto_compaction_limit` as `raw_max_tokens`. The second passes `--autocompact 2000000` and must report the table's `context_window`. Each read leaves a folder `~/.claude/session-env/<session id>`: pass a new `--session-id`, check that its folder does not exist before the read, and afterwards delete only that folder, and only when it is empty or holds one zero-byte file named `starter`. Each read turns off claude.ai connectors in its own environment, because connecting them slows it. A read must exit successfully and report an API time of zero, and one that reports more stops the test, because `/context` is answered without a model call. The failure message says to check the account and Claude Code version before changing the table, because Anthropic is still rolling Auto out.
   - Extend `live_codex_model_table_matches_the_cli_model_list`: for each public model in `codex debug models`, `context_window × effective_context_window_percent / 100` must equal the table's `auto_compaction_limit`, `max_context_window × effective_context_window_percent / 100` must equal the table's `context_window`, and each size option's `model_context_window × effective_context_window_percent / 100` must equal its `tokens`.

### Definition of done

- Unit tests in core: a record without the key reads `1m`, `auto` or nothing by harness, in the current shape and in the legacy `profiles` shape; a registry without the key loads and is not rewritten; a stored name is kept as written in each shape; a record with the key round-trips; registration without a limit saves the built-in default; a limit on an Antigravity agent is refused on write and fails validation on read; `fork_agent` and `register_codex_fork` copy the source's setting.
- Unit tests on the tables: every listed model has both numbers; both built-in defaults are options of their table; the fixture cases pass in Rust and in TypeScript. The cases include an alias, a 200K id, an id that is not listed, an id ending in `[1m]`, no model, each Codex window, and a saved `1m` on a 200K id, whose effective setting is `auto`.
- Unit tests in the app crate: an unknown name is refused with the accepted names, also when it is the one saved; the JSON the add-agent form sends creates an agent with its limit; an attached session takes the built-in default when Agent Defaults holds another limit; a model change to `claude-sonnet-4-6` on a `500k` agent leaves `500k` saved; `SelectionChanges` keeps, resets and sets as step 4 says, for a harness with a compaction limit and for one without; `ops::change::create_agent` saves the Agent Defaults limit as it is, including a `1m` for an agent on `claude-sonnet-4-6`; a `config.yaml` without the key loads the built-in defaults, in the current and the legacy shape, and an unknown value loads as the built-in default.
- Component test in `SettingsView.test.ts`: changing the default model keeps `default_compaction_limit` in the saved preferences.
- Run the two table live tests with the `test-live-claude` and `test-live-codex` recipes from the `Makefile`, with the test's full name in place of the harness name, so the flags match the recipe. Expected on Claude Code 2.1.358 and Codex 0.177.3: both pass. Then change one number in each table, confirm that the matching test fails and names the model, and restore the number.
- `make check` passes.

## Milestone 2. Pass the limit to the harnesses

### Goal and outcome

Every Claude Code and Codex process that Switchboard starts for an agent's turn or compaction runs with the agent's effective setting.

- A Claude agent on a size runs every turn, manual compaction and context breakdown with that size, whatever size is saved in Claude Code. A Claude agent on `auto` with a model set runs them with Anthropic's Auto for that model.
- A Codex agent on a size runs every turn and manual compaction with that window. A Codex agent on `auto` gets no window from Switchboard, as today.
- A queued message keeps the limit captured when it was submitted, as it keeps its model and effort.
- The command under "Resume in terminal" passes the agent's limit when the effective setting is a size, and nothing about the limit on `auto`. The dialog shows the command for the agent's setting as it is when the dialog opens.
- After this milestone every existing Claude agent runs at 1M, or on Auto when its model is listed with a 200K window.

### Implementation outline

Every path that starts a harness process for an agent, and what carries the limit on it:

| Path | Where the arguments are built | What carries the limit |
| --- | --- | --- |
| A Claude turn: a first turn, a resumed turn, a fork's first turn, a workflow step, a forward, an MCP send | `build_args` in `crates/harness/src/claude_code/mod.rs` | The flag or the `--settings` entry in step 1. |
| A Claude manual compaction (`/compact`) and context breakdown (`/context`) | The same `build_args`. `maintenance_argv_matches_send_argv_except_the_positional` keeps the three argument lists equal. | The same. |
| A Codex turn: `codex exec` and `codex exec resume` | `build_args` in `crates/harness/src/codex/mod.rs` | `-c model_context_window=<n>`. |
| A Codex manual compaction: a `codex app-server` | `requests` in `codex/compaction.rs` | `model_context_window` in `thread/resume`'s `config`, beside `model_reasoning_effort`. |
| A Codex fork: `codex exec fork` | `fork_args` in `codex/fork.rs` | Nothing. A fork runs no model call, and the fork's first turn carries the window. |
| "Resume in terminal" | `interactive_resume_command` in `crates/harness/src/resume.rs` | See step 4. |

No other code starts a harness process for an agent. The Codex account-usage read and the version reads start a process for no agent and carry nothing.

Each path uses the agent's effective setting, so a record that holds `1m` on a listed 200K model is passed as `auto`. A queued message's snapshot holds the saved setting and the model, and the effective setting is worked out from the two when the turn starts.

1. **Claude Code.** For a size, `build_args` adds `--autocompact <tokens>` with the option's `tokens` as a decimal number, before the `--` separator. For `auto` on an agent with a model set, it adds one member to the settings object that holds `deniedMcpServers` today, keyed by the agent's model string as `--model` receives it:

   ```json
   { "modelSettings": { "opus": { "autoCompactWindow": "auto" } } }
   ```

   Claude Code takes one `--settings`, so the deny list and this member belong to one object, built in one place, and the flag is passed once when the object has any member. The deny list's entries do not change. For `auto` on an agent with no model set, nothing is added, so Claude Code uses the size saved for the model it runs, if one exists. A size adds no `modelSettings` member. A setting name the table does not hold has the effective setting `auto`, so it is passed as `auto` is, with no case of its own and no warning.

2. **Codex.** For a size, `build_args` adds `-c model_context_window=<n>` with the option's `model_context_window`, on a first turn and on a resume, among the flags before the `--` separator. `auto` adds nothing. `fork_args` adds nothing for the limit. `CompactionTarget` carries the same number into `thread/resume`'s `config`.

3. **The queued-send snapshot.** `SelectionSnapshot` in `crates/dispatcher/src/lib.rs` gains the limit. `ProjectDispatchContextFactory::selection_snapshot` in `desktop/src-tauri/src/dispatch_context.rs` fills it, and `run_turn` copies it onto the agent record it dispatches with.

4. **"Resume in terminal."** `interactive_resume_command` takes the agent's record and works out its effective setting. For a size it adds `--autocompact <tokens>` to the `claude --resume` command and `-c model_context_window=<n>` to the `codex resume` command. For `auto` it adds nothing. The Antigravity command does not change. The module's doc comment, which says the command passes no model flag, gains the limit. For a card's own actions, `refreshAgentSessionInfo` in `Sidebar.svelte` fetches the agent's session info and keeps it, and tries again on hover only until a session file or a command exists. The dialog does not use that kept command, which can name a limit that is not the agent's. Each opening of the dialog starts its own fetch, and until that fetch succeeds the dialog shows no command and Copy and Run are disabled. It says that the command is loading, or why it could not be fetched, and it ignores a reply that arrives after it closed or opened for another agent. `ui/CopyButton.svelte` gains a `disabled` prop for this.

5. **`docs/harness-behavior.md`.**
   - §3.3 states what Switchboard now passes for each harness, and records the reads under "Verified on 2026-12-28" above, this milestone's live results, and that `--strict-mcp-config` changes what Claude Code reports on Auto, which is why the live tests leave that flag out.
   - §3.16 adds `model_context_window` to the keys Switchboard passes with `-c`, on turns and in the "Resume in terminal" command, with what a release that drops the key would break: every turn of a Codex agent whose setting is a size, and its "Resume in terminal" command. §3.15 adds `-c model_context_window=<raw tokens>` to that command, and says that Codex runs a terminal session started with `-c` without its shared background server.
   - §3.13 says that the `--settings` object with the deny list also holds the limit's entry, for an agent on `auto` with a model set.
   - §3.9 says a manual compaction carries the limit. Its sentence that calls `--autocompact` and `autoCompactWindow` an unbuilt surface is corrected.
   - §6: the open item about the gauge, in the entry for Claude 2.1.329 to 2.1.358, is closed. The open item about `-c` keys, in the entry for Codex 0.174.0 to 0.177.3, names the context window beside the effort.

6. **The minimum Claude Code version.** Switchboard holds no minimum version for a CLI today, so this milestone changes none. If `claudeCodeModels.json` holds one for Claude Code when this milestone is built, raise it to 2.1.358 in this commit, because this is where the flag starts being passed.

### Definition of done

- Unit tests on Claude arguments: a size adds the flag before `--` and no `modelSettings`; `auto` with a model adds exactly one `--settings`, whose JSON holds today's deny list entries and one `modelSettings` key, the agent's model string; `auto` with no model adds no `modelSettings`; `auto` with no own MCP server still passes the `modelSettings` object; a record that holds `1m` on `claude-sonnet-4-6` is passed as `auto`. `maintenance_argv_matches_send_argv_except_the_positional` runs with a size and with `auto` on an agent that has a model, and asserts that the compaction and context lists hold the flag or the `modelSettings` member, because equal lists could all lack it.
- Unit tests on Codex arguments: a size adds the `-c` pair on a first turn and a resume, among the flags; a fork's arguments hold no window; `auto` adds none; the compaction's `thread/resume` holds the window in `config` for a size and omits it for `auto`.
- Fixture-process tests in `crates/harness/tests/`. `fake_codex` writes the arguments it receives to a file when its fixture holds `// argv_to:<path>`, and `fake_claude` gains the same directive. A Claude turn and a Codex turn, each dispatched through its adapter, hand the process the limit. A real Claude turn reports no window, so this is the check that a turn's arguments reach the process. A Claude compaction has no such test, because `fake_claude` opens its last argument as its fixture and a compaction's last argument is `/compact`. `maintenance_argv_matches_send_argv_except_the_positional`, extended as above, checks its flags.
- Unit tests on the queued send, in the app crate, and on the resume command: a queued send dispatches with the limit captured at submission after the agent's setting changes; the resume command holds the flag for a size and not for `auto`, for both harnesses.
- Component test in `Sidebar.test.ts`, with a delayed reply to the fetch: after an agent's setting changes from `1m` to `auto`, opening "Resume in terminal" shows no command and nothing to copy while the fetch is pending, and then shows and copies a command without `--autocompact`. Others cover a fetch that fails, an agent with no session to resume, and a late reply for another agent's dialog. The existing resume-dialog tests in that file wait for the new fetch.
- New live test `live_claude_compaction_limit_sets_the_window_claude_reports`. It sends one prompt, "Reply with the single word ack", on Haiku. The temporary folder holds a `.claude/settings.local.json` that saves 1,000,000 for `claude-haiku-5-5`. With the agent on `500k`, dispatch the turn, then `context_report` must give 500,000 as the window. With the same record on `auto`, `context_report` must give the table's Auto number for Haiku 5.5. It would catch a flag Claude Code refuses or ignores, and an Auto entry that a saved size overrides.
- New live test `live_codex_compaction_limit_sets_the_window_codex_records`. It sends three such prompts on GPT-6 Luna: a first turn on `475k` must record a 475,000 window, a resume on `828k` 828,400, and a resume on `auto` 258,400.
- Extend `live_codex_compact_succeeds_and_the_conversation_continues`: its agent runs its turn on `475k` and is then set to `828k`, and the compaction must report an 828,400 window, which shows that `thread/resume` applied the new setting. If it fails, stop and report: the plan's Codex compaction step has to change.
- Run the three by name as in Milestone 1. Record what each showed in §3.3.
- `make check` passes.

## Milestone 3. The gauge and the MCP `context` object

### Goal and outcome

A Claude agent's gauge and the `context` object show how close the conversation is to the agent's compaction limit.

- A Claude agent on `auto` on Sonnet 5.6 at 350,000 tokens reads `350k / 400k` and `88%`, and on `1m` reads `350k / 1M` and `35%`. A Codex agent's gauge reads as it does today.
- The gauge has a tooltip that names both numbers.
- `context` holds `used_tokens`, `window_tokens`, `window_fraction`, `compaction_limit_tokens` and `compaction_limit_fraction`. It holds no `fraction`.

### Implementation outline

1. **One rule, in two copies.** The gauge rule lives in `desktop/src/lib/contextOccupancy.ts` and in `desktop/src-tauri/src/ops/context.rs`, and both run `desktop/tests/fixtures/context-occupancy.json`. Extend the rule, both copies and the fixture together. Its new inputs are the agent's harness and model and its effective setting, as they are when the figure is read. Its outputs:
   - `window_tokens` and `window_fraction`: today's window and today's `fraction`. The window is the one reported with the current size, or by the turn before it when a compaction reported none.
   - `compaction_limit_tokens`:
     - For a Claude agent on a listed model, the limit in tokens. The reported window is not used, because it is the window of the model the last turn ran on.
     - For a Claude agent on a model that is not listed, a size's token count, or the reported window when that is smaller. On `auto` it is the reported window.
     - For a Codex agent, the reported window.
   - `compaction_limit_fraction`: the current size divided by `compaction_limit_tokens`. It can be above 1.
   - No figures at all when the current size is above the reported window or no window was reported, as today. That holds on a listed model too: the table's numbers are used only when a window was reported, so without one there is no gauge.
   - The current size on its own, whenever a finished turn or a compaction recorded one, with or without a window. Milestones 4 and 5 compare a limit with it. A reopened Claude conversation can have a count without a window: the count is in the session file, and the window comes only from a sidecar that matches one turn (`apply_meta_sidecar_overlay`).

2. **`ContextFigures`** takes the new shape. `ContextStore` keeps what it keeps today, the token count and the reported window, and the figures are computed with the agent's record where each reply is built:
   - `list_agents` in `ops/read.rs`, from the roster as it is after the listing's waits. An agent with no figures has a null `context` here, and none in the replies below.
   - `read_latest_reply` in `ops/read.rs`, through `known_context`, from the record as it is after the transcript is read. `wait_agent` returns that reply as `output` for an idle agent.
   - `wait_send` and `wait_any_send`, through `add_context` in `ops/send.rs`, for each completed recipient of a finished send.

   These replies also answer for a project that is not loaded, so they take the record from the project's read-only roster, not from the cache of loaded agents. `read_latest_reply` reads it through `agent_in_project`, and `add_context` reads it once for each finished send. `add_context` returns no error: it leaves `context` out for a recipient that was removed since, and for every recipient when the roster cannot be read. The `list_agents` description in `mcp/tools.rs` names the five fields.

3. **The gauge** in `desktop/src/lib/components/Sidebar.svelte` shows the current size over `compaction_limit_tokens`, with `compaction_limit_fraction` as its value, and is not rendered when that fraction is above 1. The row keeps today's format: the detail, then the percentage, with no separator between them, and token counts in whole thousands from 10k up (`formatTokens`). The comment above the `Meter` shows this format. The meter is wrapped in a `Tooltip` with `focusable={false}`, because a click on an element that has a `tabindex` does not collapse the card (`cardClickToggles`). Its label is "350k tokens in the conversation, of a 400K compaction limit": the size as the gauge writes it, and the limit with an uppercase K or M, after "an" where the number needs it, as in "an 828K". When a Claude agent's gauge divides by the reported window, the label ends "of a 200K context window".

4. **The context breakdown does not change.** It divides by the window Claude Code reports.

### Definition of done

- Fixture cases, passing in both copies:
  - A Claude size on a listed model, and Claude `auto` on a listed model.
  - A record that holds `1m` on a listed 200K model, which divides by 200,000.
  - A listed 1M model whose last turn reported a 200,000 window, which divides by the limit.
  - On a model that is not listed: Claude `auto`, and a Claude size larger than the reported window. Each gives the window.
  - A Codex agent on any setting, which gives the window.
  - A current size above the limit and below the window, which gives a fraction above 1.
  - A current size above the window, and a turn on a listed model with a token count and no window. Each gives no figures and still gives the size.
- Rust tests: `list_agents`, `read_latest_reply` and a finished wait each report the five fields and no `fraction`. `read_latest_reply` and a finished wait report them for a project that is not loaded. A finished wait whose recipient was removed since reports the others' figures and none for that recipient.
- Component tests in `Sidebar.test.ts`: the two readings in the outcome list; a Codex agent's reading by its reported window; no gauge row when the size is above the limit; the tooltip's text in both forms; a click on the gauge still collapses the card; a change of limit or model shows with no new turn; "Compact context" and "Context breakdown" stay in the agent's menu while the row is hidden.
- Browser test: extend `desktop/tests/browser/agent-context-row-fit.browser.test.ts`, whose fixture is a Claude agent with both of the row's buttons, with the widest reading that row can now hold: `500k / 500k` and `100%`, from a Claude agent on `500k`. Expected: the "Context" label is not clipped at the default width, and at the minimum width it is clipped by at most 40px, so that part of it stays visible. The bound the test sets today for a narrower reading stays. If either fails, stop and report the measured overflow.
- `make check` passes.

## Milestone 4. The field in the window, and the model-switch warning

### Goal and outcome

A person can read and change an agent's compaction limit in the window, and is warned before a model switch that leaves the conversation at or over the limit.

- "Compaction limit" sits below "Reasoning Effort" in the add-agent form, where it is above "Agent name", in the "Model settings" dialog and in Agent Defaults, for Claude Code and Codex. Antigravity has no field.
- An agent's card shows its limit in a control after the model and effort ones, with a menu that lists the same options and saves a pick at once.
- The field offers Auto with its number and each size that fits the model.
- In the "Model settings" dialog and in the card's menu, an option that is not larger than the current size is greyed out and reads "Would compact now", except the one the agent already has. In the dialog a line gives the current size and the lowest limit that is larger.
- The model control on an agent's card says, before a switch takes effect, that the harness may compact the conversation on the next message.
- Cancel and "Create agent", or "Attach agent", stay in view in the add-agent dialog, whose form the field makes taller.

### Implementation outline

1. **One field for three forms.** All three forms render `desktop/src/lib/components/AgentSelectionEditor.svelte`. Add a `Select` below the effort editor, shown when the harness has a compaction limit. `ui/Select.svelte` renders a native select and takes a `disabled` flag for each option, which step 2 uses. The field's options are Auto, then the sizes that fit `selection.model`, smallest first. `compactionLimitOptions` in `compactionLimit.ts` builds them, with the rule and the text of step 2, for this field and for the card's menu. Auto's label is "Auto (400K)", with the model's Auto number in whole thousands and an uppercase K, so 258,400 reads "258K". It is "Auto" when the model is not listed. The selected option is the selection's effective setting. The draft keeps the saved setting until the person picks an option, so a size the model cannot take shows as Auto and stays saved. Under the select is the help text, with the harness's name: "When the conversation nears this size, Claude Code replaces its older messages with a summary. A higher limit uses more of your plan. Auto is Claude Code's own limit."

2. **The dialog.** In the `current` context the editor takes two new props from `Sidebar.svelte`: the agent's current size, and the effective setting the agent had when the dialog opened, which is worked out from `editBaseline` and not from the draft.
   - An option whose limit in tokens is known and is not larger than the size is disabled, and its text is the label followed by "Would compact now", as in "300K · Would compact now".
   - The option for the setting the agent had when the dialog opened is never disabled, so a person who picks another option can pick that one again. Picking it again, while the draft's model is the one the dialog opened with, puts the saved setting back in the draft.
   - When any option is disabled, a line under the field reads "The conversation is 320k tokens. The lowest limit you can pick now is 400K.", naming the smallest limit that is larger than the conversation. When no other option can be picked, the line reads "The conversation is 990k tokens. No other limit can be picked until it is compacted." When Auto is the only other option that can be picked and its number is not known, the line ends "Auto can still be picked."
   - Save sends `compaction_limit` through `selectionChanges` only when the person picked an option that differs from the saved setting.
   - The rule is checked again on Save, and only for a limit the person changed. `canSaveSelection` checks the model and effort, and is also false while `selectionPatch` holds a `compaction_limit` whose limit in tokens, on the draft's model, is not larger than the current size, which covers a reply that arrives while the dialog is open.
   - A draft that changes only the model skips the compaction-limit check and sends no `compaction_limit`. It still passes the model and effort validation that `canSaveSelection` runs today: for Claude Code and Codex the editor replaces an effort the new model does not accept with a quick choice it does, or clears it. The dialog can change the model: turning off the quick choice that is the agent's model moves the agent to another choice. While the draft's model differs from the opening one and the draft's effective limit in tokens is not larger than the size, the dialog shows the note that the model control shows (step 4).

3. **The add-agent form and Agent Defaults** pass no size, so nothing is disabled there. The collapsed summary of each harness in Agent Defaults stays `model · effort`.

4. **The model control.** `AgentSelectionChip.svelte` with `axis="model"` takes the current size. Its `activationLabel`, which appends "effort becomes High" today, appends a note, from `modelSwitchNote` in `agentSelection.ts`, when the switch would leave the agent with a known limit in tokens that is not larger than the size. The limit is that of the agent's effective setting on the target model. The note follows the model's label and the separator the effort note uses. Text: "Codex may replace older messages with a summary on the next message: the conversation is 400k tokens, and the limit on GPT-6.3 Astra is 258K." When both notes apply, the effort note comes first. The note appears in both of the control's forms: the tooltip of the two-choice toggle, which a new install's Codex agents have, and the item of the menu for three or more choices. Neither `Tooltip`'s label nor the menu's `MENU_CONTENT_CLASS` sets a width limit, so the model control sets one on each, and the note wraps inside it.

5. **The limit control on the card.** `AgentSelectionChip.svelte` takes a third axis, `limit`, and `Sidebar.svelte` renders it after the effort control for Claude Code and Codex, also for an agent with no model or effort set.
   - It shows the effective setting as "1M", "500K" or "Auto". Its tooltip and accessible name read "Compaction limit: Auto (400K)".
   - Its menu lists every option that fits the agent's model, with a check mark on the one in effect. It uses no quick choices. When only Auto fits, the control is a label with no menu, as the effort control is for a model with one effort.
   - Picking an option saves it at once and sends only `compaction_limit`. Picking the one in effect saves nothing.
   - The rule of step 2 applies, with the option in effect in place of the opening one, and is checked again when an option is picked. The tooltip of a disabled option gives the size: "The conversation is 320k tokens."
   - A reply can disable an option while the menu is open. The card passes `ui/DropdownMenuItem.svelte` a `tooltip` of `null` for an option that has none at the moment, which keeps the item mounted, and so focused, when it gains one. Enter on a disabled option saves nothing.

6. **The height of the add-agent form.** With the field, the form is taller than the app's default window, 1100 by 720. `CreateAgentForm.svelte` lays out both places that show it:
   - In the dialog, the fields scroll above a fixed row that holds Cancel and "Create agent" on the "Create new" tab, and Cancel and "Attach agent" on "Attach existing". The row also shows the error of a request that failed, and the problem with the name that disables the second button, which the dialog shows there instead of under the field.
   - The page for a project with no agents grows with the form, so its heading and its button can both be reached by scrolling.

### Definition of done

- `AgentSelectionEditor.test.ts`:
  - The field renders for Claude Code and Codex and not for Antigravity.
  - The options for `sonnet`, for `claude-sonnet-4-6` (only "Auto (200K)"), for an id that is not listed (every size and "Auto"), for `gpt-6.2-sol` and for `gpt-6.3-astra`.
  - With a size of 320,000 on `sonnet` at `1m`, 300K is disabled with "Would compact now", the line names 400K, and the 1M option stays enabled.
  - With an opening setting that is not larger than the size, picking another option and then the opening one again works.
  - With a size that no other option exceeds, the line says no other limit can be picked. With only Auto left and no number for it, the line says that Auto can still be picked.
  - A model change that the selected size no longer fits shows Auto and leaves the size in the draft.
- `Sidebar.test.ts`: saving the dialog after picking Auto calls `setAgentSelection` with only `compaction_limit`; for an agent that holds `500k` on `claude-sonnet-4-6`, the dialog shows Auto, and saving a quick-choice change sends no `compaction_limit`; a reply that takes the size past the drafted limit while the dialog is open disables Save; a draft that changes only the model, to one that accepts the agent's effort and whose limit is not larger than the size, shows the note, saves, and sends no `compaction_limit`; the model control's tooltip and menu item carry the note when the limit is not larger than the size, and do not otherwise.
- `Sidebar.test.ts`, for the limit control: what it shows and its accessible name for a size, for Auto and for a name the table does not hold; every option for Claude Code and for Codex, with the one in effect marked; a pick sends only `compaction_limit`, and a pick of the one in effect sends nothing; the options the size has reached are disabled, except the one in effect; a pick is refused when a reply has just taken the size past it; a label for a model that takes only Auto, and the saved size again on a model it fits; no control for Antigravity.
- `CreateAgentForm.test.ts` and `SettingsView.test.ts`: the field's place in the form, the limit in the create call, from Agent Defaults or as picked, `default_compaction_limit` in the saved preferences, Auto's label following the default model, and a collapsed summary that still reads `model · effort`.
- Browser test, after the pattern of `desktop/tests/browser/dropdown-overflow.browser.test.ts`: with the sidebar against the right edge of the viewport, where the app docks it, and at the minimum sidebar width, the toggle's tooltip and the menu each stay inside the window and show the whole note. `SidebarHost.svelte` puts the sidebar at the left edge, and takes `dockRight` to put it at the right.
- Browser tests on the card's controls. At the app's default sidebar width, read from `AGENTS_SIDEBAR_DEFAULT_WIDTH` (280px), the model, effort and limit controls share one line for every model in the Claude and Codex pickers with every effort and limit it takes. GPT-6.3 Astra on Medium may wrap, because it fits with less than a pixel to spare. At the minimum width, 200px, they wrap onto two lines with no label cut, on a Claude card, a Codex card and a card with the widest labels. The limit menu and the tooltip of a disabled option stay inside the window, and Enter saves nothing on an option that a reply has just disabled.
- Browser tests on the add-agent form, at 1100 by 720 and at other heights: the row's buttons are in view on both tabs while the fields scroll, the name field can be read when the keyboard reaches it, a failed create's error is in view with the form at its top, the problem with the name is in view with the form at its top and at its end, and the page for a project with no agents scrolls from its heading to its button.
- `make check` passes.

## Milestone 5. The MCP tools

### Goal and outcome

An orchestrating agent can set and read an agent's compaction limit.

- `create_agent` and `set_agent_model_and_effort` take `compaction_limit`, and `list_agents` shows it.
- A limit that is not larger than the current size is refused, unless it is the one already in effect. The error gives both numbers and the lowest limit that can be set, and says nothing changed.
- A model switch that sets no new limit is saved even when the limit on the new model is not larger than the current size. The result then carries a warning, if Switchboard holds the size.

### Implementation outline

1. **Arguments** (`desktop/src-tauri/src/mcp/tools.rs`, `ops/change.rs`).
   - `create_agent`: an omitted or null `compaction_limit` takes the Agent Defaults limit and saves it as it is. When the agent's model cannot take it, the agent's effective setting is `auto`. A blank string sets `auto`: `ops::change::create_agent` turns it into `auto` itself, as `SelectionChanges` does, because `create_agent_in_project_impl` reads a blank as missing and would save `1m` for Claude. A name must be one of the harness's options and must fit a listed model. Otherwise the tool returns `invalid_argument` with the values the model accepts.
   - `set_agent_model_and_effort`: omitted keeps the saved setting, whatever the call does to the model. Null or a blank string sets `auto`, and a name is checked as for `create_agent`, against the model the call leaves the agent on. A call that passes only `compaction_limit` leaves the saved effort as it is. With all three fields omitted the tool returns the record, as today.
   - For an Antigravity agent, in both tools, an omitted, null or blank value changes nothing, and a name returns `invalid_argument`.

2. **The current-size rule.** It applies when the call passes `compaction_limit` and the agent's effective setting after the call differs from the one before it.
   - The tool gets the current size from what `ContextStore` holds. Only when the store's state for the agent is `Unknown`, which means nothing has reported since launch, does the tool start or join a read through `ContextStore::ensure_reading`, as `list_agents` does. A settled result is used as it is, even when it holds no count, because `ensure_reading` starts a new read whenever none is running. The wait for the read ends before `registry_write` is taken.
   - A read still running after `CONTEXT_READ_WAIT` returns a new `AppError` variant, whose message says that the read of the agent's session file did not finish, that nothing changed, and to call again. It has the wire code `TimedOut` has today, and is its own variant because `TimedOut`'s message says nothing was sent. A wait that is cancelled returns `AppError::Interrupted`.
   - `set_agent_model_and_effort` in `ops/change.rs` is async and takes a home folder and a cancellation token for this read, as `list_agents` does.
   - A name or effort the model does not accept is refused before the tool waits for a read. The comparison runs inside `update_agent_selection_impl`'s merge, under the registry lock, on the merged selection and the size Switchboard holds at that moment.
   - When the limit in tokens is known and is not larger than the size, the tool returns `invalid_argument`. Text: "Compaction limit 300k is 300,000 tokens, which is not larger than the conversation's current size of 320,000 tokens. The lowest limit that can be set now is 400k. Nothing changed." When Auto and a size have the same number, the error names the size. When no option is larger than the size, the error says to compact the agent first. When no size is larger and Auto has no known number, it says that only `auto` can be set until then.
   - There is no check when the agent has no finished turn or compaction that recorded a size.

3. **The warning.** It applies when the call changes the model, sets no limit that differs from the one in effect, and leads to a limit in tokens that is known and is not larger than the current size. The change is saved, and the result is the record's fields with a `warning` string beside them, absent when there is no warning. A call that also sets a different limit is checked by step 2 instead, which can refuse it. The warning uses the size Switchboard holds and never reads a session file, so with no size held there is none. Text: "The conversation is 400,000 tokens and the compaction limit on gpt-6.3-astra is 258,400, so Codex may replace older messages with a summary on the next message." On a call that clears the model, the text names "the harness's default model".

4. **Replies.** Every reply that carries an agent's record reports the agent's effective setting as `compaction_limit`, so a saved size that the agent's model cannot take reads `auto`. Those replies are `list_agents`, `create_agent`, `rename_agent`, `set_agent_model_and_effort` and the fork receipt.

5. **Descriptions.** The tool descriptions say what the alignment text's "The MCP tools" section lists: the values for each harness; that `compaction_limit` in a reply is the setting in effect, which is `auto` while the agent's model cannot take its saved size; that Settings hold `1m` for Claude Code and `auto` for Codex unless changed; that Auto is Claude Code's own lower limit, which uses less of the plan; how large Auto is on each model the tables list, built from their `auto_compaction_limit`, with the size most models share stated once for "every other known model", or for "all known models" when all share one, and each size given by the name of the harness's option of that size, or else rounded to thousands; that 828K is Codex's largest limit and uses more of the plan's allowance; that each harness compacts a little before `compaction_limit_fraction` reaches 1; that a value above 1 means the conversation is larger than the limit; that a model-only switch returns no warning while Switchboard holds no size for the agent; and that for a model Switchboard's tables do not list, on Auto, `compaction_limit_tokens` is the context window. `compact_agent` names `compaction_limit_fraction` as the number to read. `create_agent` and `set_agent_model_and_effort` take the rules and values they share from one block of text. Claude Code cuts a description at 4,096 characters, so the ids in the largest group of models are left out.

### Definition of done

- Rust tests in `ops/tests.rs` and `mcp/tests.rs`:
  - Each row of step 1 for both tools, an Antigravity agent included.
  - A refusal that leaves the record unchanged and names both numbers and the lowest limit, and one that names the size when Auto has the same number.
  - A limit change on an agent nothing has reported for since launch, which reads the session file and is then refused.
  - No refusal, and no new read, when the store's settled result for the agent holds no size.
  - The new error, with its wire code, while the read is still running, and `AppError::Interrupted` when the wait is cancelled.
  - A model switch that saves and returns `warning`, and one with room that returns none.
  - A model-only switch on an agent Switchboard holds no size for, which saves with no warning and starts no read.
  - A `500k` agent switched to `claude-sonnet-4-6`, whose reply and `list_agents` entry read `auto` while its record holds `500k`, and which reads `500k` again after a switch back to `sonnet`.
  - `create_agent` on `claude-sonnet-4-6` with an Agent Defaults limit of `1m`, whose reply reads `auto` and whose record holds `1m`.
  - The tool schemas and descriptions. For every model in both tables, the size of Auto that the description gives, and whether it says the model takes only Auto, are compared with the table. A table whose models share one size reads "all known models". No description passes 4,096 characters.
- `make check` passes.

## Milestone 6. The docs

### Goal and outcome

The docs describe the setting, the gauge and what stays inexact, and no doc tells a person to set a harness's own limit to get what the setting now does.

### Implementation outline

Each entry in `docs/limitations.md` is one or two lines and leads with what the person notices.

| File | Change |
| --- | --- |
| `docs/limitations.md` | Replace the entry "Claude Code can compact a conversation at about 367K tokens", which tells people to run `/autocompact 1M`, with one that says a Claude agent starts on 1M and how to pick Auto. Rewrite the Codex gauge entry, which tells people to set `model_context_window`, to point to the setting. Add the five entries under "What would stay inexact" in the alignment text. Add one entry each for: a Claude agent's context breakdown on Auto, which can show a different total than the gauge; a Claude agent with no model set, which on Auto uses the size saved in Claude Code for the model it runs, if there is one; a `model_context_window` in the Codex config, `~/.codex/config.toml` or a trusted project's, which Codex uses on Auto while the label shows the model's default; where Codex's 475K and 828K come from, and how 475K differs from Auto on a model whose Auto is 475K; the terminal session's limit on Auto; the warning Codex shows in a terminal session when the limit is a size; the gauge, which is not shown while the conversation is larger than the limit; the Claude Code version, which is 2.1.358 or later; and an older Switchboard installed after this update, which loses each agent's compaction limit when it saves the project. The entry on compacting says that Antigravity has no limit to set, and the entry on the context breakdown says to open it again for a current reading, because there is no Refresh button. An entry that says where to pick a limit names the agent's card. |
| `README.md` | The feature bullet "A model and reasoning effort for each agent" gains the compaction limit, which can be set from the card, and says the card shows how close the conversation is to it. One clause each. |
| `docs/user-guide.md` | A paragraph after the one on model and effort says where the limit is set and changed, that a change applies to messages sent after it, what the gauge divides by, and when the gauge is not shown. |
| `docs/system-design.md` | The "Context utilization" and "Context after last turn (%)" entries in §7 state the new denominator. The sentences in §7 that say a queued message keeps a snapshot of its model and effort add the limit, and the entry on an agent's status names the limit control among the ones that stay visible. The entry on selecting a model and effort in §9 describes the limit as the selection's third member. The deferred item on the harness's interactive interface in §11 says what "Resume in terminal" does. Resolved item 10.11, on compaction, says that each Claude Code and Codex agent has a limit. Resolved item 10.12, which says no model-to-window map ships, states that the model tables hold each model's context window and Auto limit and that two live tests check them. |
| `docs/harness-behavior.md` | §3, §3.1, §3.3 and §3.9 say what the gauge divides by. §3.4 says how `create_agent` and `set_agent_model_and_effort` treat an omitted, null or blank limit and that a reply shows the setting in effect, and that the Codex table live test also checks the windows. |
| `docs/harness-update-review.md` | In the "Last reviewed" table, the Codex row's list of `-c` keys gains `model_context_window`, and the Claude Code row's open item about compaction near 367,000 tokens under a 1M gauge is closed. The checklist items "Invocation flags", "Codex app-server protocol (manual compaction)" and "Resume command" name the new flag, the new `config` key and the new arguments. The model catalog step names the tables' new numbers and the two table live tests. |
| `docs/backlog.md` | Delete the entry "A Claude agent's context gauge does not show how close it is to compacting", which this change builds. |
| `docs/mcp-server.md` | No change. It lists no setting of an agent. |

### Definition of done

- `grep -rn "autocompact 1M\|model_context_window" README.md docs/limitations.md docs/user-guide.md` finds no instruction to set a harness's own limit.
- `make check` passes. Its Prettier check covers `README.md` and skips `docs/`.

## Checks a person makes in the running app

An agent cannot keep `make dev` open, so these are made after Milestone 5 by a person, or by an agent in a debug build. Each needs a signed-in Claude Code and Codex.

1. An existing Claude agent's "Model settings" shows 1M, and its gauge divides by 1M.
2. The add-agent form shows the field below "Reasoning Effort" and above "Agent name" for Claude Code and Codex, with the help text, and no field for Antigravity. Agent Defaults shows it, and Auto's number follows the default model.
3. Set a Claude agent to 500K and send one message. Its context breakdown reads `/ 500k`, and its gauge tooltip names a 500K compaction limit.
4. Set that agent to Auto. Its gauge reads `/ 400k`.
5. On a Claude agent with a conversation, the "Model settings" dialog greys out each size that is not larger than the current size, with "Would compact now", and the line under the field names the lowest limit.
6. Set a Codex agent to 828K and send one message. Its gauge reads `/ 828k`.
7. Open "Resume in terminal" for that Codex agent. The command holds `-c model_context_window=872000`. Run it, send one message in the terminal, and read the last `task_started` record of the thread's rollout file: `model_context_window` is 828400.
8. Set the Claude agent of check 3 to 500K again and open "Resume in terminal". The command holds `--autocompact 500000`. Run it and run `/context` in the terminal: it reports a 500k window. Then set the agent to Auto and open the dialog again: the command holds no `--autocompact`.
9. If a Codex agent on Auto and GPT-6.2 Sol has a conversation above 258,400 tokens, hover the model control's switch to GPT-6.3 Astra. It carries the warning, and the whole note is readable. The component and browser tests cover this when no such agent exists.
10. Double-click the left edge of the agents sidebar to set its default width, 280px. On the cards of a Claude agent and a Codex agent, the limit control sits after the model and effort ones on the same line, and its menu lists the options of check 1. GPT-6.3 Astra on Medium can wrap.

### Results

The orchestrating agent made checks 1, 3 and 6, and with the user check 10, in debug builds of this branch with an empty project store. The machine's `~/.claude/settings.json` saves 1,000,000 for `claude-opus-5-6`. The implementing agent made checks 7 and 8 in a pseudo-terminal. Checks 2, 4, 5 and 9 were made by tests only: a dialog in a covered window does not finish closing, and 5 and 9 need a conversation larger than a limit.

| Check | How it was made | What it showed |
| --- | --- | --- |
| 1 | In the running app, for a new Claude agent and a new Codex agent. By tests for an existing agent and for the gauge. | "Model settings" for the Claude agent shows 1M with the help text, and the options Auto (400K), 300K, 400K, 500K and 1M. The Codex agent shows Auto (475K) and offers 475K and 828K. A saved record without a limit reads as `1m` (`agent.rs`), and the gauge reads `350k / 1M 35%` (`Sidebar.test.ts`). |
| 2 | By tests, not in the running app. | The field sits between the reasoning effort and the agent name, and Antigravity has none (`CreateAgentForm.test.ts`). The help text names the harness (`AgentSelectionEditor.test.ts`). Auto's number follows the default model in Agent Defaults (`SettingsView.test.ts`). |
| 3 | In the running app. By a test for the tooltip. | With one message sent, the saved record holds `500k`, and the gauge and the context breakdown both read `61k / 500k 12%`, on `claude-opus-5-6`. The tooltip names the agent's compaction limit (`Sidebar.test.ts`, on Auto and on 1M). |
| 4 | By a test, not in the running app. | When the limit changes from 1M to Auto, the gauge goes from `150k / 1M 15%` to `150k / 400k 38%` with no new turn (`Sidebar.test.ts`). |
| 5 | By tests, not in the running app. | At 320,000 tokens on 1M, 300K is disabled with "Would compact now", and the line names 400K (`AgentSelectionEditor.test.ts`). |
| 6 | In the running app. | With one message sent, the saved record holds `828k`, the gauge reads `30k / 828k 4%`, and the thread's rollout file records `model_context_window` 828400 for that turn. |
| 7 | In a pseudo-terminal, with the command `interactive_resume_command` builds for a GPT-6 Luna agent on `828k`. By tests for the dialog. | The command holds `-c model_context_window=872000`, and the turn sent in the terminal recorded 828400. |
| 8 | In a pseudo-terminal, with the commands built for a Haiku 5.5 agent on `500k` and on `auto`. By tests for the dialog. | The command for `500k` holds `--autocompact 500000`, and `/context` reported 500k. The command for `auto` holds no `--autocompact`. |
| 9 | By tests, not in the running app. | The control's tooltip and its menu item carry the warning (`Sidebar.test.ts`), and each shows the whole note inside the window (`model-switch-note-fit.browser.test.ts`). |
| 10 | In the running app. By tests for the Claude card's menu, the default width and what a pick does. | With the sidebar at 279px, the Claude card (Opus, XHigh, 500K) and the Codex card (GPT-6.2 Sol, XHigh, 828K) each show the three controls on one line. The Codex menu lists Auto (475K), 475K and 828K. By test, the Claude menu lists every option for Sonnet, and the controls share a line at 280px (`agent-selection-row-fit.browser.test.ts`). A pick sends only the limit, and an option the conversation has reached is disabled (`Sidebar.test.ts`). |

## The pull request

- Propose the pull request when Milestone 6 is committed. The orchestrating agent decides when it is opened.
- Its description holds the block quote under "What the release notes would say" in the alignment text, word for word, under a heading that says it is the release-notes text. The maintainer pastes it into the release's description.
- It carries no `skip-release-notes` label, because the change ships in the app.
- It states the approved break: in the MCP `context` object, `fraction` is now `window_fraction`.
- It states the result of each live test and each check above.

## Read before starting

Read these before Milestone 1.

- `AGENTS.md`, `docs/ui-conventions.md`, and `docs/harness-behavior.md` §3.3, §3.9 and §3.16.
- [Set the auto-compact window](https://code.claude.com/docs/en/model-config#set-the-auto-compact-window) and [Sessions that run past 400K by default](https://code.claude.com/docs/en/model-config#sessions-that-run-past-400k-on-auto) in Claude Code's model configuration page.
- [OpenAI's Codex models page](https://learn.chatgpt.com/docs/models) and [OpenAI's Codex pricing page](https://learn.chatgpt.com/docs/pricing).

## Out of scope

- A compaction limit for Antigravity agents.
- A size other than the listed options.
- Reading a limit from a harness while the app is open.
- Copying a size saved in Claude Code into Switchboard.
- Removing or overriding `CLAUDE_CODE_AUTO_COMPACT_WINDOW`.
- Any figure for where a harness starts compacting.
