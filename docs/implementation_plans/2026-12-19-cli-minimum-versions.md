# Show when a CLI needs an update, and update it from Switchboard

**The problem**

- **Switchboard never says when a CLI is out of date.** It runs whatever version of Claude Code, Codex, or Antigravity a user has installed. Nothing in the app tells the user that their version is too old for Switchboard, or older than the version Switchboard was last tested with.
- **A CLI that is too old fails without saying why.** It fails with its own error message, which does not say that an update would fix it and can point away from the fix. On Codex 0.158.0, a GPT-6.1 Sol turn failed with "The 'gpt-6.1-sol' model is not supported when using Codex with a ChatGPT account", which is also what Codex says about a model that does not exist (`docs/harness-behavior.md` §3.3). The same failure is expected today for every turn of a new Codex agent on a Codex older than 0.166.0, the minimum that Codex's model catalog gives for the agent's default model, GPT-6.2 Sol. It has not been reproduced for that model.
- **Codex users are the most likely to fall behind.** A Codex installed with npm or Homebrew does not update itself, and Codex shows its "update available" notice only in its interactive session, which Switchboard never uses. Source: `tui/src/updates.rs`, `tui/src/update_action.rs`, and `cli/src/main.rs` in Codex's source at 0.177.3.

**The proposal**

- **Two versions per CLI.** Each Switchboard release would record the minimum version Switchboard needs, and the newest version Switchboard was tested with.
- **An Update button in the "Supported CLIs" list.** A CLI's row would show the button whenever the installed version is older than the tested version, with a warning when it is also below the minimum.
- **A dot on the Settings button.** The gear would show a dot while any CLI has an Update button, because a user who is working in a project does not otherwise see the list.
- **One-click update.** The button would run the CLI's own update command in a terminal window.
- **A warning on a failed turn.** When a turn fails and the agent's CLI is below the minimum, Switchboard would add a warning to the failure's text, as a line of its own below the CLI's error, and save it with the turn. It would say that the CLI is older than Switchboard supports, that this may be the cause, and that the update is in Settings → Agents.
- **No version check before Codex's `--trust` flag.** Switchboard would pass the flag to every Codex, where today it passes it only to Codex 0.169.0 or newer. Codex 0.168.0 and older would stop working in Switchboard, except in the folders where Switchboard does not pass the flag.

## The two versions

- **The minimum** is the oldest version on which every model in Switchboard's model picker runs the model that Switchboard's model list names, and on which every CLI feature that Switchboard uses without checking the version first works. A feature that Switchboard checks the version for, such as Antigravity's usage limits from 1.5.22, does not raise the minimum. Below the minimum, some agents' turns fail, or run a different model than the one the user picked.
- **The tested version** is the newest version that a harness review has tested. A harness review is the check the maintainer runs on a new CLI release, following `docs/harness-update-review.md`. That file's "Last reviewed" table records each tested version today, and the app does not read it.

| CLI | Minimum | Why this minimum | Tested version |
| --- | --- | --- | --- |
| Claude Code | 2.1.358 | By default, every turn of a Claude agent passes the agent's compaction limit to Claude Code, and Switchboard does not check the version first. 2.1.358 is the only release on which that was run, and `docs/limitations.md` gives users that number. The picker's Opus and Sonnet name the 5.6 models from 2.1.354 on, so the models alone would give 2.1.354. | 2.1.358 |
| Codex | 0.177.0 | Codex's model catalog gives 0.177.0 as the minimum for the picker's GPT-6.3 Astra. OpenAI's server refuses a model to a Codex that is too old for it, as `docs/harness-behavior.md` §3.3 records for GPT-6.1 Sol, and the version the server enforces can be higher than the catalog's. | 0.177.3 |
| Antigravity | 1.5.13 | The 1.5.13 binary listed the picker's Gemini 4 Carbon in `agy models` on 2026-12-03, according to `docs/harness-behavior.md` §6. No harness review has run Carbon on 1.5.13. | 1.5.25 |

- **The Antigravity minimum is an estimate.** For Claude Code, the version each model needs is on record: Switchboard's harness reviews recorded the Claude Code version at which each picker alias started running its current model. For Codex, the model catalog gives a minimum version for each model. Google publishes neither for Antigravity, and it changes Antigravity's model list on its servers without releasing a new CLI. The Antigravity minimum is therefore the oldest version on record as listing the current models, not one on which every model was run: a harness review ran Gemini 4 Neon and Hydrogen on 1.5.13, and none ran Gemini 4 Carbon on it.
- **The Codex minimum is the catalog's number, which can be lower than the version OpenAI's server enforces.** For GPT-6.1 Sol the catalog gave 0.153.0, and the server refused the model on Codex 0.158.0 and served it on 0.159.0 (`docs/harness-behavior.md` §3.3). Whether the server enforces 0.177.0 for GPT-6.3 Astra has not been probed. On a Codex at or above the catalog's number and below the version the server enforces, the row would show "Update available" where it should show the warning, and a failed turn would get no warning.
- **The models set Codex's and Antigravity's minimums, and the compaction limit sets Claude Code's.** A compaction limit is the conversation size at which the CLI replaces older messages with a summary, and Switchboard passes a size to Claude Code with the `--autocompact` flag.
- **The Claude Code minimum can be higher than needed.** The first Claude Code release with the compaction flag is not established: the 2.1.234 binary contains the flag, and 2.1.358 is the only release it was run on (`docs/harness-behavior.md` §3.3).
- **While Claude Code's two versions are equal, its row would show the "too old" message or nothing,** and never "Update available".
- **Switchboard's other features work on older versions than the minimums.** Codex's `--trust` flag, which Switchboard would pass without a check, needs Codex 0.169.0. The breakdown in the context meter works on Claude Code 2.1.274, the oldest version known to give it. The Usage limits card is inferred to need Codex 0.154.0: the harness review of that release recorded the field the card depends on as new, and no document states the version. According to Antigravity's changelog, 1.4.11 added the field that tells a turn that hit Antigravity's 24-hour time limit from a finished one.

## How the versions are kept current

- **Reading only, with no test runs or probes.** Every number below comes from reading code, changelogs, or catalogs.
- **The first values** are the ones in the table. They come from reading the adapter code, Codex's source and model catalog, Claude Code's changelog and the harness reviews' records, and Antigravity's changelog.
- **Each harness review would set the tested version** to the version it tested. This adds one step to the review playbook.
- **The minimum would change only when the picker gains a model, when a picker entry starts to name a newer model, or when Switchboard relies on a new CLI feature.** A picker entry starts to name a newer model when a Claude Code alias moves, as "Fable" did to Fable 5.2. A new CLI feature here means one Switchboard uses without checking the version first. Whoever makes that change would raise the minimum to the version the model or feature needs: from Codex's model catalog for Codex, from the version at which the alias moved for Claude Code, and to the tested version for Antigravity, since Google publishes nothing better.
- **Both numbers would sit in the CLI's model list file,** such as `desktop/src/lib/codexModels.json`. Both the window and the Rust code already read those files, and a person who adds a model to the picker would see the minimum next to it.
- **New numbers would reach users only with a new Switchboard release,** because the model list files are built into the app.

## What the user would see

The "Supported CLIs" list appears in Settings → Agents and on the welcome screen. Switchboard shows the welcome screen whenever no project is selected, which includes a user who has projects and has selected none. Each row shows whether the CLI is installed, its version, and whether it is signed in. Today a row never compares the version with anything. The quoted text below is example wording.

| Installed version | What the row would show |
| --- | --- |
| Below the minimum | A message in the warning color, such as "Codex 0.160.0 is too old for Switchboard. Update to 0.177.0 or newer.", and an Update button. |
| At or above the minimum, below the tested version | A message such as "Update available: Switchboard is tested with Codex 0.177.3.", and an Update button. |
| At or above the tested version | No message and no Update button, as today. |
| Not readable, or 0.0.0 | No message and no Update button, because there is no version to compare. A Codex built from source reports 0.0.0. |
| Not installed | "Not installed" and the "Setup guide" button, as today. |

- **The Update button would be a filled button** in the style of "Add project" in both cases, so that an available update is obvious even when the installed CLI works.
- **The Settings gear would show a dot** whenever at least one CLI's row has an Update button. Without it, a user working in a project would see the Update button only by opening Settings → Agents, because the welcome screen shows only while no project is selected.
  - The gear sits at the top of the projects sidebar, and in the title bar when the sidebar is collapsed.
  - While the dot shows, a click on the gear would open Settings at the Agents page, where the row and its Update button are. The keyboard shortcut and the command palette would keep opening Settings at the page last viewed, as the gear, the shortcut, and the palette all do today.
  - The dot would be independent of Switchboard's own Update button, which the app's updater shows immediately left of the gear when a new version of Switchboard is ready to install. Both could show at once.
  - The dot would go away once no CLI's row has an Update button, such as after the user updates and returns to Switchboard.
- **A pre-release would count as older than its release,** so 0.177.0-alpha.1 would be below a minimum of 0.177.0.
- **Switchboard would never refuse to start an agent because of its CLI's version.** The agent's turns would run, and a turn the CLI cannot handle would fail with the CLI's own error message, as happens today. Below the minimum, the failure's text would also carry the warning described under "The warning on a failed turn". On Codex 0.168.0 and older, every turn that gets `--trust` would fail this way, as "Codex's `--trust` flag" describes.

## The Update button

- **It would open Terminal or iTerm, whichever is chosen in Settings → General → External Apps,** and run the CLI's own update command there: `claude update`, `codex update`, or `agy update`.
  - The setting supports those two apps and is Terminal unless the user changed it, so the button works on a fresh install.
  - "Resume in terminal", in an agent's menu, already opens a terminal the same way.
  - The first time Switchboard does this, macOS would ask the user to allow Switchboard to control Terminal.
  - When the terminal cannot be opened, such as when the user refuses that permission, the row would show the error and the update command with a button to copy it. The "Resume in terminal" dialog shows its command, a copy button, and the error in the same way today.
- **The command would name the binary Switchboard finds when the button is clicked, by its full path,** such as `/opt/homebrew/bin/codex update`, and not by a bare name such as `codex`, which the terminal's shell would look up itself. A bare name can update a different install than the one Switchboard runs, for example when the shell has an alias named `codex`, or when the user changed their `PATH` after Switchboard started. "Resume in terminal" passes a bare name today, and that would not change.
  - For a moment after Switchboard finishes reading the login shell's `PATH`, that binary can differ from the one whose version the row still shows.
  - The full path would not fix the version-manager case below. There the full path is the version manager's launcher, which picks a version by the folder it runs in, so the update would apply to the version picked for the folder the terminal opens in.
- **The update would run in a terminal window, not in the background,** because it can ask the user for input, such as a password that npm or Homebrew requires, and because the user can see what ran.
- **Switchboard would run each CLI's own update command,** because each command detects how its CLI was installed and runs the right upgrade. Switchboard would then need no install-detection logic of its own for three CLIs. The commands differ in what they do:
  - `codex update` runs the upgrade for npm, Homebrew, bun, pnpm, or OpenAI's installer script, whichever installed Codex, without asking anything. When it cannot tell how Codex was installed, it prints an error with a link to Codex's install docs. Source: Codex's `update_action.rs` and `main.rs` at 0.177.3.
  - `claude update` updates Claude Code's native install itself. On a Homebrew install it only prints the `brew upgrade` command, according to Claude Code's docs, so the user runs that command in the same window.
  - `agy update` updates Antigravity. We have not run it, and its help text says nothing more.
- **The update would install the CLI's newest release, not the tested version.** After an update, the CLI can be newer than the tested version, and its row then shows no message.
- **Running turns would be neither waited for nor stopped.** A turn that is running would finish on the CLI process it started with, and the agent's next turn would start the updated CLI. We have not tested an update during a running turn.

## The warning on a failed turn

Today a failed turn shows the CLI's own error message and nothing from Switchboard about the CLI's version. Switchboard saves that message with the turn, so it shows again after a restart. The quoted text below is example wording.

- **When a turn fails and the agent's CLI is below the minimum, Switchboard would add a warning to the failure's text and save it with the turn.** The warning would be a line of its own after the CLI's error, in the error's own style, and the CLI's text above it would stay as it is. It would say that the CLI is older than Switchboard supports, that this may be why the turn failed, and that the update is in Settings → Agents, such as "Codex 0.160.0 is older than Switchboard supports, which may be why this turn failed. Update it in Settings → Agents."
- **The warning exists because the CLI's own error can point away from the fix.** Codex's refusal of a model to a Codex that is too old for it reads like its refusal of a model that does not exist, or like a plan limit.
- **Every such failed turn would get the warning, whatever caused the failure,** which is why it says the old version may be the cause.
- **The warning would stay on that turn for good.** It would show after a restart and after the CLI is updated, and it would keep naming the version the CLI had when the turn failed.
- **It would show wherever the failure's text shows.** In the window, those places are the transcript, the column of a failed recipient of a message sent to several agents, the "Failed" row a turn shows after a restart, the agent card's "Last turn failed" tooltip, a workflow's failure reason, and a pinned failed reply.
- **It would reach the readers of the failure's text outside the window too:** an agent that reads the turn through Switchboard's MCP server, and the note that a forward of an idle agent sends when that agent's latest saved turn failed. A forward that is waiting on the turn when it fails is not sent, as today, so it carries no warning.
- **A failed compaction and a failed context breakdown would show the warning in the window, where their error shows today.** An agent that waits on a compaction through the MCP server would get it with the error too. Switchboard saves neither of these failures today, so after a restart the warning would be gone along with the error. A pinned failed reply shows no error after a restart today, so it would show no warning then. When Switchboard's write of a turn's failure reports an error, which it logs and carries on from today, the warning can be lost with the error after a restart.
- **The version compared would be the one Switchboard remembers for the CLI,** which is the one it last read for the list. For Codex, it can be the previous binary's for a moment after Switchboard starts finding a different Codex binary.
- **These would get no warning:**
  - A cancelled turn.
  - A message that fails before its turn starts, such as one that is too large to pass to the CLI, or one whose CLI could not be started.
  - A turn that fails before Switchboard has read the CLI's version, such as one sent through the MCP server just after launch.
  - A turn whose CLI version is unreadable or 0.0.0.
  - A failed fork.
- **A Switchboard release that raises a minimum would put no warning on the turns that failed before it,** because Switchboard adds the warning when the turn fails.

## Reading the version again after an update

- **Today the list reads each CLI's version once per launch.** Switchboard runs `--version` once and remembers the answer until it quits. After an update, the list would therefore keep showing the old version and the Update button until the user restarts Switchboard.
- **Switchboard would run `--version` again and compare the result at launch and each time the user returns to its window,** such as after the update finishes in the terminal. It would do so whether or not the list is on screen, so the dot would be right for a user who never opens Settings.
- **The list's Refresh button would read each installed CLI's version again too.** Today the button checks again where each CLI is installed and whether the user is signed in, and shows the version Switchboard remembered. A row would now show a message and an Update button that follow the version, so a Refresh that left the version as it was would look broken.
- **Nothing else would read a version again,** including opening the list. A CLI that updates itself while the user stays in Switchboard would therefore keep its old version in the list until the user next returns to the window or clicks Refresh. Every other use of a CLI's version would keep the one Switchboard remembers, as today. Switchboard's one version check would not change: it reads Antigravity's usage limits only from 1.5.22 or newer, and it reads the version each time.

## Codex's `--trust` flag

- **Switchboard would pass `--trust` to every Codex, without checking Codex's version.** The flag makes Codex load a project folder's own Codex settings. Today Switchboard reads Codex's version once for each project folder, and passes the flag only to Codex 0.169.0 or newer, the first release that accepts it. It would pass the flag in the same folders as today: every folder except one the user marked untrusted in Codex, and none when Codex's config file cannot be written.
- **Codex 0.168.0 and older would stop working wherever Switchboard passes the flag.** Such a Codex rejects the flag, so every turn and every fork that gets it would fail with Codex's own "unexpected argument '--trust'" error. Today those versions run without the flag. In a folder the user marked untrusted, and when Codex's config file cannot be written, Switchboard would pass no flag, and those versions would keep running. Codex 0.169.0 was released on 2026-11-13.
- **The reason is a simpler Switchboard.** It would no longer read Codex's version before a turn or a fork, or remember a version for each project folder. Codex 0.168.0 is also below the minimum of 0.177.0, so its row would show the warning and the Update button.

## Cases with a less obvious outcome

- **A Switchboard release raises the minimum above the user's installed CLI.** The row's warning would appear once the user installs that Switchboard release. Their agents would keep running, and a turn that fails from then on would get the warning. Turns that failed before the release would not.
- **Claude Code or Antigravity updates itself.** Claude Code's native install and Antigravity both update in the background. The row would show the new version the next time the user returns to Switchboard's window or clicks the list's Refresh button, or at the next launch, and the Update button would go away if the new version is current. Opening the list would not show it sooner.
- **The user updates a CLI after one of its turns failed with the warning.** The row's message and its Update button would go away, and the dot too once no other CLI's row has an Update button. The warning would stay on the turn that failed, naming the old version, and a turn that fails afterwards would get none.
- **The user runs a version manager.** Tools such as mise and asdf install several versions of a CLI and pick one per project folder. The row would show the version found outside any project, so a project whose folder picks an older Codex would get no warning in the list, no dot, and no warning on its failed turns. If that Codex is 0.168.0 or older, every turn in that project that gets `--trust` would fail with Codex's own error and nothing from Switchboard, where today those turns run. The Update button would update the version picked for the folder the terminal opens in, as described under "The Update button". That version need not be the one that project uses, and it can be older than the version the row shows.

## What this costs, and what it leaves unsolved

- **The dot would appear after each release that raises a tested version.** Every user whose CLI is older than the new tested version would see it. For someone in the middle of work, that is a small interruption, even when their CLI works.
- **The warning can appear on a failure the old version did not cause.** Every turn that fails while the CLI is below the minimum gets it, so a turn that failed for another reason, such as a lapsed sign-in, would also say that the old version may be the cause.
- **The warning is permanent.** It would stay on the failed turn after the CLI is updated, and on a turn that failed for another reason, and nothing in Switchboard would remove it.
- **The warning would reach other readers of the failure's text,** including an agent that reads the turn through the MCP server and the note that a forward of an idle agent whose latest saved turn failed sends to another agent. An agent cannot open Settings → Agents, so it can only pass the warning on.
- **A message that fails before its turn starts would get no warning.**
- **A CLI that updates itself in the background would keep its old version, its message, and its Update button in Switchboard until the user next returns to the window or clicks the list's Refresh button.** The dot would stay for the same time, and a turn that fails in that time would get a warning that names the old version.
- **On Codex 0.168.0 and older, every turn and every fork that gets `--trust` would fail** with Codex's own "unexpected argument" error, where today they run. The two exceptions are under "Codex's `--trust` flag". A turn that fails would get the warning. A fork would show only Codex's error.
- **A project whose folder picks an older CLI through a version manager would get no row warning, no dot, and no warning on its failed turns.**
- **On a Codex older than 0.126.0, the Update button would not update Codex.** It runs `codex update`, which that Codex takes as the prompt of an interactive session.
- **The Antigravity minimum is an estimate, and the Codex minimum can be lower than the version OpenAI's server enforces,** as described above.
- **Only a new release can lower a minimum set too high.** Until then, the warning would show to users whose CLI works, in the list and on their failed turns, where it would stay.

## Implementation plan

> Treat the implementation details as working assumptions. The decisions below identify what the approver agreed to and what remains open.

The approver is Switchboard's maintainer. An orchestrating agent briefed this plan and relays the maintainer's decisions. Two reviewers read three earlier versions of this plan. This version has not been reviewed.

- **The maintainer approved** the direction of the alignment doc above as it was first written, and decisions 1 to 10 below.
- **The maintainer has not yet read** the alignment doc's current text. Decision 12 lists the parts of it that the orchestrator chose.
- **The maintainer chose not to review decisions 12 to 17 and 19,** after the orchestrator said that they change nothing a user sees. The maintainer read decision 18 and judged it obvious. Don't ask the maintainer to review decisions 12 to 19 again.
- **The milestones build what the alignment doc above says.** Its title is "Show when a CLI needs an update, and update it from Switchboard". Ask the orchestrator before departing from a statement in it.

### Decisions

**Agreed by the maintainer**

1. **The warning on a failed turn is part of this plan,** not a later change, because the CLI's own error points away from the fix.
2. **The dot shows whenever a row has an Update button,** below the minimum and below the tested version alike, because the maintainer wants to know whenever a newer version they should install exists.
3. **Nothing about how Switchboard works today changes, apart from the feature's own parts and decisions 4, 6, and 8,** because the maintainer agreed to a feature and not to changes in how the app already works. The feature's own parts are the two versions, the rows with the Update button, the dot, reading versions again, and the warning on a failed turn. Decisions 4, 6, and 8 each change something Switchboard does today, and the maintainer agreed to each. "Rules for every milestone" says what to do with a fix that would change anything else.
4. **Switchboard passes `--trust` to every Codex, and its check of Codex's version goes,** because the maintainer prefers the simpler Switchboard. The maintainer knew that this changes today's behavior, that Codex 0.168.0 and older stop working wherever Switchboard passes the flag, that Codex 0.169.0 was released on 2026-11-13, and that the tests of the check go. Milestone 2 names what goes, and no other milestone removes an existing test.
5. **A CLI too old to have an `update` command gets no handling,** because the maintainer judges those versions too old to add a check for. Every row that is behind has the Update button.
6. **When a started turn fails and its CLI is below the minimum, Switchboard adds the warning to the failure's text as a line of its own, and saves it with the turn,** so that the warning behaves like the CLI's error: it stays on the turn, and it shows wherever the failure's reason shows. Today Switchboard saves the CLI's text unchanged. The maintainer knew that:
   - The warning is a line of its own after the CLI's text, in the error's own style, and not an element of its own.
   - It stays on that failed turn for good, including after the CLI is updated.
   - An agent that reads the turn through the MCP server gets the line.
   - A pinned failed reply and a failed compaction get it with no rule of their own. A failed compaction is not saved today, so after a restart its warning is gone along with its error.
7. **Switchboard reads each installed CLI's version again every time the user returns to its window,** whether or not the list is showing, so that the rows, the dot, and the warning are right for a user who never opens the list. The read at launch is the one that happens today.
8. **The list's Refresh button also reads each installed CLI's version again,** because a row now shows a message and an Update button that follow the version, and a Refresh that leaves the version as it was looks broken. Today the button checks again where each CLI is installed and whether the user is signed in, and shows the version Switchboard remembered. The maintainer knew that this changes what an existing control does.
9. **The update command names the binary by its full path and has no `cd`.** The command that opens the terminal returns the command it attempted together with the error, so the row shows the command that was attempted. The install status carries no command.
10. **The macOS automation prompt's text is reworded** to cover running an update, because `NSAppleEventsUsageDescription` describes only resuming a session today.

**Open, owned by the maintainer**

11. **Whether an agent may run `claude update`, `codex update`, or `agy update` for real on the maintainer's Mac.**
    - **Working assumption:** no agent runs any of the three in any form, `--help` included, and no milestone's definition of done depends on a real update. The review playbook records that some `agy` subcommands treat `--help` as an ordinary argument and run.
    - **Needed by:** before the pull request merges, because its description has to say what was not verified.
    - **If the answer is yes:** no code changes. An agent runs each real update once, with the command the Update button builds, and records what the command printed and asked. That adds one check to milestone 5.
    - **What stays unverified without it:**
      - What `agy update` does, including whether it asks for input.
      - Whether `claude update` on a Homebrew install runs the upgrade or only prints the `brew upgrade` command.
      - That a real update started by its full path updates the install at that path. For a Codex installed with npm, `codex update` runs `npm install -g @openai/codex` with the `npm` on the terminal's `PATH`, according to Codex's source at 0.177.3.
      - What a turn that is running during a real update does.
    - **What would verify it:** one real update of each CLI from the Update button, by the maintainer or by an agent the maintainer allows.

**The orchestrator's choices, which the maintainer chose not to review**

12. **Parts of the alignment doc:**
    - Which failed turns get the warning and which get none, and which version it compares, under "The warning on a failed turn".
    - That opening the list reads no version again, and what stays out of date between two reads.
    - The costs under "What this costs, and what it leaves unsolved".
    - The corrected reasons for the Codex and Antigravity minimums and for the feature minimums.
    - The definition of the minimum, and the rule for when it changes.
    - The statements about the full path, the failure text in the row, Terminal or iTerm, Switchboard's own Update button, and the gear click.
13. **The warning's rule:**
    - The dispatcher adds the line at the three points where it finalizes a started turn's failed outcome. It edits the message before anything uses it, so the journal, the event, and a message's waiters carry the same text.
    - One adapter method returns the line or nothing. It compares the version Switchboard remembers for the CLI with the minimum. It starts no process, does no I/O, and never waits for a version read that is running. Codex keeps one remembered field for it and does no `PATH` lookup. Milestone 6 states which writes reach that field.
    - Every kind of turn that passes through those points gets the line: a message's turn, a compaction, and a context breakdown. For the last two, the dispatcher's own waiters get `Idle` as today, and whatever reads the `TurnEnd` event gets the text with the line, which includes an MCP `wait_send` on a compaction.
    - These get no line: a cancelled turn, a completed turn, a message that fails before its turn starts, a turn that fails before the first version reading exists, and a CLI whose version is unreadable or 0.0.0.
    - The window gets no code for the warning, and the MCP server's instructions do not change.
    - The version is the one Switchboard remembers for the CLI, so a project whose folder picks an older CLI through a version manager gets no line.
14. **The rules of a read-again,** which constrain only the new code:
    - Only a return to the window and a click on the list's Refresh button ask for one (decisions 7 and 8). Opening the list asks for none, and every other caller keeps the remembered version. `SettingsView.svelte`, the refresh store's existing functions, and project creation stay as they are today, and no existing test changes.
    - It runs only for a CLI that the same status call found installed.
    - A remembered version is in one of three states: not read yet, read with a version, or read with no version. A read-again that does not finish with an answer, because it could not start or because it timed out, changes nothing.
    - A `version()` call that has a remembered version never waits for a read-again and never runs `--version`. What `version()` does on its first read stays as it is today.
    - An older read-again never replaces a newer one's result in the remembered version.
    - What a read-again returns is stated once, under "What it returns" in milestone 3.
    - The window's refreshes are not joined, and the refresh store's rules do not change. The list can therefore show an older version than the remembered one when a reply built before a read-again finished arrives after that read-again's reply, and the next refresh corrects it.
15. **Codex's version cache stays as it is,** because the list's reading still uses it. Milestone 2 removes only what the `--trust` check alone used.
16. **The comparison runs in Rust, and the install status carries its answer to the window,** for the rows and the dot. The new fields are optional in TypeScript, because an existing test builds a status without them.
17. **Two keys in each model list file, and no minimum on each model entry,** because every rule compares against the CLI's minimum.
18. **The dot appears only where the gear renders,** which the maintainer read and judged obvious, needing no decision. `App.svelte` renders no gear while the workspace has no projects and its settings can be saved, and none in the Git view while the projects sidebar's saved state is open, so no dot shows in those two states.
19. **One pull request, with the milestones as its commits.** If a reason to split it appears, raise it with the orchestrator.

**Choices made in this plan**

20. **A version is read again through the install status command,** which gains an optional argument. A call without the argument does what it does today, so no existing caller or test of that command changes.
21. **A read-again stores its result by swapping in a cell that is already filled.** It never writes into the cell that a first read fills, so what `version()` does on a first read does not change.
22. **The dispatcher asks the adapter for the line when the turn fails,** and not when it starts, so a long turn is compared with the version Switchboard remembers at its failure. `run_turn` therefore hands `drain_turn` the adapter.
23. **The return to Switchboard is the window's `focus` event and its `visibilitychange` to visible,** which `App.svelte` already uses to list projects again.
24. **The Antigravity usage check keeps its own version parser,** because that check does not change, and its test pins that `1.5.22-rc.1` counts as 1.5.22.
25. **Stand-in CLIs on a dev instance show each state,** as described under "Seeing each state in the running app". They are not committed.
26. **The Refresh button asks for the read-again after it is released,** where it starts the sign-in checks, so the button waits for what it waits for today.

**Screenshots.** The maintainer's requirement for screenshots, and the orchestrator's choices about them, are under "Screenshots for the maintainer" below, where each is marked.

**Challenging a working assumption.** Items 12 to 26 and the orchestrator's choices about screenshots are working assumptions. Challenge one only with new evidence: something found in the code, a test result, or an outside requirement that would make it wrong or force a workaround. Report what you found, why it matters, and what you would do instead, and wait for an answer before changing the plan. Don't challenge one over a preference, and don't build around one quietly. The same rule applies to items 1 to 10 and to the maintainer's requirement for screenshots. Build item 11 to its working assumption until the maintainer answers.

### What this plan rests on

**Run on the maintainer's Mac, on 2026-12-20 unless a bullet gives another date**

- **The installed CLIs on 2026-12-30:** `claude` 2.1.358, `codex` 0.177.3, and `agy` 1.6.6. All three are at or above the tested versions, so no row shows a button with the real CLIs.
- **`--version` times, six runs each:** `claude` 2.1.337 took 16 ms on the first run and a median of 12 ms after it. `codex` 0.177.3 took 172 ms and 37 ms. `agy` 1.6.1 took 429 ms and 77 ms.
- **A scratch zsh startup folder sets the `PATH` that Switchboard captures.** `$SHELL +m -ilc`, the command `run_login_shell_path` runs, printed a `PATH` of the scratch folder and four system folders when `ZDOTDIR` named a folder whose `.zshrc` sets `PATH`. This was not run through Switchboard.
- **The installed app's process runs in the folder `/`,** which is where it reads the list's versions. `lsof` showed that working folder for the running Switchboard. The folder under `make dev` was not checked.
- **`agy --version` contacts no network and starts no updater,** on `agy` 1.6.6 on 2026-12-31.
  - It was run in the folder `/` under a `sandbox-exec` profile that ends a process at its first network call, its first child process, or its first file write outside `/dev`. It printed `1.6.6` and exited with status 0 in 10 of 10 runs. Under the same rules, `nc`, a DNS lookup, a shell that starts a child, and `touch` were each ended.
  - It looks up three macOS services and no other: `com.apple.logd`, `com.apple.system.notification_center`, and `com.apple.system.opendirectoryd.libinfo`. With a fourth rule that ends a process at a lookup of any other service, 10 of 10 runs printed the version.
  - After 14 runs outside a sandbox, no file under `~/.gemini`, `~/.cache/antigravity`, or Antigravity's folders in `~/Library` had changed, the binary kept its size and modification time, and no `agy` process was left.
  - An `agy` run that is not `--version` writes a log under `~/.gemini/antigravity-cli/log/`, and each of the 151 logs there records the updater's choice: it skips when its last check was under 15 minutes ago, and starts a background update process otherwise. The last check was 28 hours before these runs, and they wrote no log.
  - This does not cover a later `agy` version, which can behave differently.
- **`claude --version` contacts no network, starts no process, and writes no file,** on Claude Code 2.1.358 on 2026-12-31 and 2027-01-01. Under the same three sandbox rules, 10 of 10 runs printed the version from the worktree and from `/`. It looks up one macOS service, `com.apple.system.notification_center`.
- **`codex --version` contacts no network and starts no process, and it writes one temp folder,** on Codex 0.177.3 installed with npm, on the same two days.
  - The `codex` on the `PATH` is a Node launcher. On Node 22.22.1 it replaces itself with the real Codex binary through `process.execve`, so no child process exists. Its code starts the binary as a child on a Node without `process.execve`, which was read and not run.
  - Each run removes the folder that the previous run left in `~/.codex/tmp/arg0-macos`, and creates a new `codex-arg0` folder there that holds an empty `.lock` file and two links to the Codex binary. That folder stays until the next Codex start.
  - With file writes allowed only in that folder, 10 of 10 runs printed the version under the network and child-process rules, from the worktree and from `/`.
  - It looks up no macOS service with the variables an app started from Finder has, and four of Apple's with only `HOME` and `PATH` set.

**Read, not run**

- **Version readings today.**
  - `ClaudeCodeAdapter` and `AntigravityAdapter` each remember one version in `cached_version` until Switchboard quits, in a cell that is written once. Callers that arrive during the first read wait for it and share it. A first read that could not start is remembered as no version.
  - `AntigravityAdapter::dispatch` reads that version when a turn starts, and so runs `agy --version` when nothing is remembered yet.
  - Codex remembers one version for each program path and folder in `VERSIONS` (`crates/harness/src/codex/mod.rs`). The list's is read in Switchboard's own folder. Each turn and fork reads one in the project's folder, for `--trust`. A read that could not start is not remembered.
  - `fetch_version_in` (`subprocess.rs`) tells a read that could not start from one that ran and reported no version, and counts a read that timed out as the second.
  - `install_status_with` in `commands.rs` takes a snapshot of the `PATH`, probes for the binary, asks for the version only when the probe found it, and marks the status provisional when the `PATH` changed meanwhile.
  - The Antigravity usage check reads the version before every read.
  - A `--version` read that hangs ends after 12 seconds: the 10-second `VERSION_PROBE_TIMEOUT` plus up to 2 seconds to end the process.
- **Readers of the model list files.** `claudeCodeModels.json` and `codexModels.json` each have three readers: `model_list.rs` in the harness crate, and `agentSelection.ts` and `compactionLimit.ts` in the window. `antigravityModels.json` has two: `antigravity/model_catalog.rs` and `agentSelection.ts`. Each reads keys by name, and none rejects a key it does not know.
- **`--trust` today.**
  - `CodexRunFlags::for_run` (`codex/run_flags.rs`) passes the flag when two functions agree. `accepts_trust` says the version is 0.169.0 or newer, unreadable, or 0.0.0. `should_pass_codex_trust` (`codex/trust.rs`) says the folder is not marked untrusted and Codex's config can be written.
  - Switchboard passes the flag to `codex exec`, `exec resume`, and `exec fork` only, and the 0.177.3 command snapshot lists it on all three.
  - `docs/harness-behavior.md` §3.14 records that an older Codex refuses the flag with "unexpected argument '--trust' found" and exit code 2, probed on 0.165.0, and that the first two pre-releases of 0.169.0 lack the flag.
  - GitHub's release for `rust-v0.169.0`, read through `gh api`, was published on 2026-11-13.
- **A Codex fork runs outside the dispatcher.** `create_codex_fork` in `commands.rs` runs `codex exec fork`, which exists since Codex 0.148.0 (`docs/harness-behavior.md` §3.5). Its failure is an error's text, which the agent card shows after "Couldn't fork".
- **The dispatcher's failure points, read on 2027-01-01** (`crates/dispatcher/src/lib.rs`).
  - `drain_turn` finalizes a started turn's failed outcome at three points: the adapter's own failed `TurnEnd`, a session locator that cannot be saved, and a stream that ends with no terminal event. For a message's turn, each point writes the outcome to the journal, emits the `TurnEnd` event, and gives the turn's waiters the outcome, with no `.await` between the three. The first two points also keep the outcome for a wait that arrives while the turn is still draining its stream. The third is found once the stream has ended, so no wait arrives after it.
  - The first point forwards the adapter's event unchanged today. The other two build their outcome in `drain_turn` and pass it to `synthesize_terminal`.
  - A cancel that fires before the adapter's terminal arrives makes `drain_turn` drop that terminal and write a cancelled one.
  - A compaction and a context breakdown pass through the same three points, and neither writes to the journal. The dispatcher's own waiters on them never get the outcome: `drain_turn` answers them `Idle` when the stream ends, which `a_failed_compactions_waiters_resolve_idle_at_drain` asserts. The app's ledger reads the `TurnEnd` event and copies a failed compaction's text, which an MCP `wait_send` on that compaction returns (`ops/ledger.rs`).
  - `run_turn` fails a message before its turn starts at four points: a refused preflight, a prompt too large for the CLI, a journal write that fails, and a launch that fails. Each emits `message_failed`.
  - `run_turn` holds the adapter, and `drain_turn` is not given it.
  - The dispatcher's tests use `MockHarnessAdapter`. The tests that build a real adapter with `new()` are live tests, apart from three unit tests in `claude_code/mod.rs` that neither read a version nor start a turn.
- **Where a failed turn's text goes, read on 2027-01-01.**
  - No code outside the adapters matches on its content. `CompactionTurn.svelte` trims it and checks whether it is empty, and the MCP server's instructions tell an agent to look in an error's words for a usage limit. The failure's kind is a separate field.
  - Four places copy it whole: the note a forward sends for an idle agent whose latest journaled turn failed (`commands.rs`), a workflow step's failure reason (`workflow.rs`), the send ledger whose entries the MCP server's waits and conversation reads return (`ops/ledger.rs`), and the window's state.
  - The window shows it in eight places, and each keeps a line break since pull request #197:
    - The `turn-error` element of `AgentMessageBody.svelte`, for a single reply and for each column of a send to several agents.
    - The "Failed" row and a column's "Failed" chip in `UnifiedTranscript.svelte`, which show a failure after a restart.
    - A failed compaction's row (`CompactionTurn.svelte`), which puts its token counts on a line of their own.
    - A failed context breakdown's note (`ContextBreakdown.svelte`).
    - The agent card's "Last turn failed" tooltip (`Sidebar.svelte`).
    - A workflow's reason (`WorkflowRunPanel.svelte` and `WorkflowSteps.svelte`).
  - A turn loaded from a session file has no `error`, and after a restart its failure shows through the journal's outcome row.
  - `PinsSidebar.svelte` renders a pinned reply through `AgentMessageBody.svelte` and draws no "Failed" row, so a pinned failed reply shows its error until a restart and none after it.
- **A remembered version and a read that is running.** Reading `cached_version` without filling it returns at once while a first read is running. Codex's cache is keyed by the program's path, which `CodexAdapter::version` finds with a `PATH` lookup.
- **How "Resume in terminal" launches.** `resume_agent_in_terminal_impl` in `commands.rs` builds the terminal's launch arguments from the command's text, and the Tauri command in `lib.rs` runs them with `run_open_argv` and returns an error as text.
- **The refresh store.** `refreshHarnessAvailability` lets overlapping refreshes write in any order, on the stated assumption that a probe returns the same value each time. `App.svelte` asks for a refresh when the window loads, which is the first read of each version. The list asks for one when it mounts and on `visibilitychange`, and its Refresh button asks for one after a re-read of the `PATH`.
- **The Refresh button today.** `recheck()` in `HarnessStatusList.svelte` calls the store's `recheckHarnessAvailability`, which clears the rows to "Checking…", re-reads the `PATH`, and ends with an ordinary refresh. `recheck()` then releases the button and starts the three sign-in checks without waiting for them. Six tests in `HarnessStatusList.test.ts` click the button. None counts the status calls, and `re-enables Refresh as soon as the PATH re-read lands, not after the auth probes` asserts that the button is enabled again while the sign-in checks are still running.
- **Existing tests of the install status.**
  - In Rust they call `install_status_with` and `install_status_for` and read the fields. Several tests define their own `HarnessAdapter`.
  - In the window, eight test files fake a backend that answers `get_harness_install_status`, beside the store's own test. Three of them reject a command they do not know: `HarnessStatusList.test.ts`, `App.test.ts`, and `WelcomeScreen.test.ts`. The other five do not. Reviewers read all eight and reported that each answers a status call that carries an extra argument.
  - Three tests assert that the command was called with `harness` alone, and one in `harnessAvailability.svelte.test.ts` builds a status typed as `HarnessInstallStatus` from today's three fields.
- **The fallback `PATH`.** While the capture is pending or has failed, Switchboard looks up a CLI on its own process's `PATH`, followed by folders such as `~/.local/bin`. The capture logs `resolved harness PATH` at `info`, the app's default level.
- **`update` in an older Codex.** Codex's `cli/src/main.rs` has no `Update` subcommand and takes a positional prompt at tag `rust-v0.125.0`, and has `Update` at `rust-v0.126.0`.
- **How pull request #194 took its screenshots.** Its description and the render code saved in the main checkout's `.pr-evidence/readme-screenshots/render-code/` show renders of the real `App.svelte` in the WebKit browser suite with a fake backend, saved with the browser suite's `screenshot` call. Those files set no theme, fix the host at 1512 px, discard what `listen` is given, and write to another worktree's folder.
- **The evidence folder.** Git ignores `.pr-evidence/` in this clone through the repository's `info/exclude` file, which its worktrees share (`git check-ignore -v` names that file). The committed `.gitignore` does not list the folder, so another clone would show its files as untracked.
- **Codex's `update` command.** In Codex's source at tag `rust-v0.177.3`, read through `gh api`, `codex update` runs the upgrade command of the install method it detects, such as `npm install -g @openai/codex` or `brew upgrade --cask codex`, and prints an error when it detects none.

**Unverified**

- **Whether the app's window receives `focus` when the user returns from Terminal.** The jsdom tests fire the event themselves. Step 7 of the maintainer's steps verifies it.
- **How each adapter reports a stand-in CLI that exits with status 1.** A failed turn is expected, and a reviewer traced it in all three adapters by reading. The warning needs that failure to be a started turn's, and not a message that failed before its turn started. The first run of the recipe under "Seeing each state in the running app" verifies it.
- **How the warning reads in each place that shows a failure's text.** Nothing was rendered for this plan. Milestone 6's screenshots show the transcript and the "Failed" row, and no screenshot shows the tooltip, a workflow's reason, a failed compaction, or a failed context breakdown.
- **Whether `make dev` prints the `resolved harness PATH` line in its terminal.** Step 2 of the maintainer's steps verifies it.
- **Whether every existing test in `App.test.ts` passes with the added refresh.** Milestone 3 sends `get_harness_install_status` with one more argument on each `focus` and `visibilitychange` event. The file's fake backend answers that call. Its tests were not read one by one.
- **Whether the render code saved from pull request #194 still runs on this branch, and how closely headless WebKit matches the app's own window.** Neither was run for this plan. Milestone 4's first screenshots verify the first, and the maintainer's steps show the real window.

### Rules for every milestone

- **Read before starting:** `AGENTS.md`, `docs/ui-conventions.md`, `docs/harness-behavior.md` §1, §2, §3.14 and §7.4, `docs/harness-update-review.md` §3 and §6, the "Authentication policing" item in `docs/system-design.md` §2, `desktop/README.md`, `crates/harness/tests/README.md`, and, for milestone 6, the module docs of `crates/dispatcher/src/lib.rs` and the doc comment on `synthesize_terminal`. What `codex update` runs is in [`update_action.rs`](https://github.com/openai/codex/blob/rust-v0.177.3/codex-rs/tui/src/update_action.rs) and [`main.rs`](https://github.com/openai/codex/blob/rust-v0.177.3/codex-rs/cli/src/main.rs) of Codex's source.
- **Change nothing else about how Switchboard works today (decision 3).** This rule is for the implementer and for anyone who reviews this plan or its code. When a fix for an edge case, for a failing test, or for a review finding would change existing behavior, such as what runs on a turn, what is stored, or how an existing screen renders, do not build it. Report it to the orchestrator as one item that says what happens today and what the fix would do, and wait for an answer.
- **Run no real update.** Run no command that passes `update` to `claude`, `codex`, or `agy`. A stand-in from the recipe below may be run by its absolute path under its scratch folder, never by a bare name.
- **Finish each milestone with `make test` passing,** and with `make test-browser` passing when the milestone adds a browser test. For a focused Rust run, keep the Makefile's flags and add a package (`-p switchboard-harness`).
- **Remove or weaken no existing test,** except the tests that milestone 2 lists by name. If any other existing test fails or would have to change, stop and report it.
- **See each new test fail once,** against the behavior before the change or a deliberately wrong value, before counting it.
- **Add no dependency.** The shared comparison keeps the hand-written parser that `--trust` uses today, which reads `0.169` as 0.169.0.
- **Make a temporary change only on a clean tree.** A change that exists to take a screenshot is made after the real work is committed, and is never made on top of uncommitted work. "Screenshots for the maintainer" has the steps.
- **Label nothing `skip-release-notes`,** because the pull request changes the built app.

### Screenshots for the maintainer

**Required by the maintainer**

- The implementer takes a screenshot of each change in the UI, including the warning on a failed turn.
- The maintainer reviews the screenshots to confirm the look and the formatting, and they are attached to the pull request.
- A temporary code change that forces a state is allowed on a clean tree only. The implementer commits the real work first, makes the temporary change, takes the screenshots, and reverts it. It never makes a temporary change on top of uncommitted work.

**The orchestrator's choices, which the maintainer has been told and can overrule**

- **When.** Milestones 4, 5, and 6 each end with their screenshots, taken after the milestone is reviewed and committed, so the tree is clean. They are the evidence for the states that the milestone's definition of done names. The maintainer looks at them while the next work proceeds. The changes to the look that the maintainer asks for are made as one follow-up and reviewed once together.
- **Inputs before source.** Produce a state through inputs: a reply or an event from the fake backend, a store's own setter, or a click. A screenshot taken from changed source can show what the real code would never render, such as a hard-coded message that skips the version comparison. Change source only for a state that no input can produce.
- **A temporary source change is never committed.** Save it as a patch file beside the screenshots, so a screenshot can be retaken after a later fix. Then discard it with git, and confirm that `git status` is clean and that `HEAD` is the commit the work started from.
- **Where.** `.pr-evidence/cli-minimum-versions/` at the worktree's root, with file names that say the state. Git ignores that folder in this clone, as "What this plan rests on" records, so its files never show in `git status`. The pull request's description step attaches the images from there.
- **Which states and which tool.** The orchestrator set the states the list must at least hold, and asked for pull request #194's method where it fits. The list and the tool below are this plan's choices within that.

**The tool**

- **The screenshots are renders of the real `App.svelte` in the WebKit browser suite, with a fake backend,** as in pull request #194, "Replace the README and Git view screenshots with invented data". That pull request used four throwaway files, which were never committed: a Vitest config that sets a device scale factor of 2, a spec that fakes `invoke` and saves each image with the browser suite's `screenshot` call, a host component, and a data file. They are saved in the main checkout's `.pr-evidence/readme-screenshots/render-code/`. Start from them, and change them as the next bullets say.
- **Fake only the backend.** The spec mounts the real `App.svelte` and supplies replies to `invoke`, so the window's own code renders each state. A CLI's row and the dot come from an install status in the shape milestone 1 defines. The warning comes from a failure's text, whose last line the spec copies from the wording in the harness crate.
- **Deliver real events.** The `listen` mock keeps each callback it is given, and the spec sends `turn_start` and `turn_end` events through it. A turn that failed while the app ran can be produced no other way, because a turn loaded from history carries no error. The failed turn after a restart comes from the fake backend's reply to the read of the project's history, with an outcome record that holds both lines.
- **Set the theme through the theme store,** with `theme.set` from `$lib/theme.svelte`. The saved setting alone does nothing here, because `main.ts` applies it and the spec does not run `main.ts`.
- **Set the host's width for each image.** For the narrow image, assert the measured width of the list's container before saving: under 24rem.
- **Reset the stores between images** with their `_testing.reset()` hooks. The updates store ignores a state whose sequence number is not higher than the last one.
- **Write to this worktree's `.pr-evidence/cli-minimum-versions/`.** The saved spec names another worktree's folder.

**What these screenshots do not prove**

- That the Rust side produces the status or the failure text the window was given. The Rust tests of milestones 1, 3, and 6 cover that, and the maintainer's steps 3, 5, 7, and 10 show it in the running app.
- That a click on Update opens a terminal. The maintainer's step 6 covers that.
- How the app's own window draws the same state, such as its fonts and its title bar. The images come from headless WebKit.

**Taking a milestone's screenshots**

The plan file is committed before milestone 1 starts, when the orchestrator authorizes it, so the tree is clean at step 1. The render files are named so that neither the browser suite's glob, `**/*.browser.{test,spec}.ts`, nor the jsdom suite's finds them, and the throwaway config names the spec by its path. Steps 2 to 4 run as one script kept in the evidence folder, whose exit trap does step 4 whether Vitest passes or fails.

1. Confirm that the milestone is committed and that `git status --short` prints nothing. Record the output of `git rev-parse HEAD`.
2. Put the render files into `desktop/` and `desktop/tests/browser/`. Milestone 4 writes them, starting from pull request #194's files. Milestones 5 and 6 copy them from `render-code/` in the evidence folder and extend them.
3. Run Vitest with the throwaway config, which writes the images into the evidence folder.
4. Move the render files back into `render-code/`.
5. Confirm that `git status --short` prints nothing and that `git rev-parse HEAD` prints the commit from step 1.
6. Add each image to `notes.md` in the evidence folder, with the commit it was taken at and the replies and events the fake backend gave.

**The states**

A list screenshot shows three rows, so two sets of rows cover the alignment doc's five row states. "Behind" is Codex 0.160.0 below the minimum, Antigravity 1.5.20 below the tested version, and Claude Code 2.1.358 current. "Unknown and missing" is Codex 0.0.0, Claude Code not installed, and Antigravity current. A state gets both themes when it shows a color that the app does not show in that place today. Each image is a PNG whose name ends in its theme, such as `m4-gear-dot-sidebar-dark.png`.

| File name | Taken after | What it shows | Themes |
| --- | --- | --- | --- |
| `m4-welcome-rows-behind` | Milestone 4 | The welcome screen's list with the warning and the update-available message. | Light |
| `m4-settings-rows-behind` | Milestone 4 | The same rows in Settings → Agents. | Light |
| `m4-welcome-rows-unknown-missing` | Milestone 4 | The welcome screen's list with the rows that show no message. | Light |
| `m4-settings-rows-unknown-missing` | Milestone 4 | The same rows in Settings → Agents. | Light |
| `m4-gear-dot-sidebar` | Milestone 4 | The gear with the dot in the sidebar's header. | Light and dark |
| `m4-gear-dot-title-bar` | Milestone 4 | The gear with the dot in the title bar, with the sidebar collapsed. | Light and dark |
| `m4-gear-dot-beside-app-update` | Milestone 4 | The dot beside Switchboard's own Update button. | Light and dark |
| `m5-welcome-rows-update-button` | Milestone 5 | The "behind" rows with their Update buttons on the welcome screen. | Light and dark |
| `m5-settings-rows-update-button` | Milestone 5 | The same rows in Settings → Agents. | Light and dark |
| `m5-settings-rows-update-button-narrow` | Milestone 5 | The same rows with the list at its narrow layout. | Light |
| `m5-welcome-row-behind-signed-out` | Milestone 5 | A row that is behind and signed out, with its Update button and its sign-in hint. | Light |
| `m5-settings-update-failure` | Milestone 5 | Codex's row with the error and the command with its copy button. | Light and dark |
| `m6-failed-turn-warning` | Milestone 6 | A turn that failed while the app ran, with the CLI's error and the warning on a line of its own after it. | Light and dark |
| `m6-failed-turn-warning-fan-out` | Milestone 6 | A send to two agents where one failed, with both lines in that agent's column. | Light |
| `m6-failed-turn-warning-after-restart` | Milestone 6 | The same failed turn loaded from history, with both lines in its "Failed" row. | Light |

**Temporary source changes**

None of these states needs one. Each is produced by a reply or an event from the fake backend, a store's setter, or a click. If a state turns out to need one, name it in `notes.md` and in the milestone's report, and follow the orchestrator's rule above: save the change as a patch file under `patches/` in the evidence folder, discard it with git, and repeat step 5.

### Milestone 1. Record the two versions and report where each CLI stands

#### Goal and outcome

Give Switchboard the two versions for each CLI, one rule for comparing a version with them, and the rule's answer on each CLI's install status. Nothing a user sees changes.

- Each model list file names its CLI's minimum and tested version, with the values in the alignment doc's table.
- Each CLI's install status says where the installed version stands: below the minimum, below the tested version, current, or unknown.
- The review playbook tells a reviewer to set the tested version, and tells whoever adds a model or relies on a new CLI feature to raise the minimum.

#### Implementation

- **The keys.** Add the top-level string keys `minimum_version` and `tested_version` to `claudeCodeModels.json`, `codexModels.json`, and `antigravityModels.json` in `desktop/src/lib/`. Each file already has a top-level `$comment` key that every one of its readers ignores, so new top-level keys break none of them. The Claude Code and Codex files have three readers each and the Antigravity file two, as "What this plan rests on" lists. Extend each `$comment` with one sentence that says what the two keys are.
- **The values.** Use the alignment doc's table, in which Claude Code's two versions are equal. If the "Last reviewed" table in `docs/harness-update-review.md` differs from this plan's table when milestone 1 starts, stop and report.
- **Reading them in Rust.** `ModelList` (`crates/harness/src/model_list.rs`) and `ModelCatalog` (`crates/harness/src/antigravity/model_catalog.rs`) gain both as optional fields, because `one_auto_size_for_every_model_is_said_of_all_of_them` builds a `ModelList` without them. The file test below is what requires both keys in the three shipped files. The window does not read the keys, because the install status carries the comparison's answer (decision 16).
- **The one comparison.** Add a module to `crates/harness/src/` that owns two things: reading a version token into three numbers and a pre-release mark, and placing an installed version against a CLI's two versions. Move `parse_version` from `codex/run_flags.rs` into it. `accepts_trust` calls it there until milestone 2 removes `accepts_trust`. The placement has four answers:

  | Answer | When |
  | --- | --- |
  | Below the minimum | The version is older than the minimum. |
  | Below the tested version | The version is at or above the minimum and older than the tested version. |
  | Current | The version is at or above the tested version. |
  | Unknown | There is no version, the version cannot be read, it is 0.0.0, or the CLI's two versions are not both known. |

- **The rules.** A pre-release of a version is older than that version. A missing patch number reads as 0. Text after `+` is ignored. These are the rules `parse_version` and its callers' tests hold today.
- **What stays.** `numeric_version` in `antigravity/account_usage.rs` stays as it is (decision 24). `subprocess::parse_cli_version` stays, because it only takes the version token out of a `--version` line.
- **Each adapter carries its CLI's two versions, or none.** Add a `HarnessAdapter` method that returns them, with a default that returns none, so the adapters that tests define compile unchanged. `ClaudeCodeAdapter::new`, `CodexAdapter::new`, and `AntigravityAdapter::new` fill them from the model list file. An adapter carries both or none: when the model list lacks either key, it carries none, and the comparison answers `unknown`, as it does for a version that cannot be read. Every other constructor leaves them empty, with a way for a test to set them, and `MockHarnessAdapter` returns none, so that an existing test gets `unknown` whatever the values in the model list files.
- **The install status carries the answer.** `HarnessInstallStatus`, in Rust and in `desktop/src/lib/types.ts`, gains three fields. Rust always sends them. The TypeScript type marks them optional, so that the existing test that builds a status from today's three fields still type-checks:

  ```ts
  version_standing?: "below_minimum" | "below_tested" | "current" | "unknown";
  minimum_version?: string | null;
  tested_version?: string | null;
  ```

  `install_status_with` fills them from the adapter's version and its two versions, so it still needs no harness identity, and its signature does not change. An adapter with no versions reports `unknown`.

#### Definition of done

- **Comparison tests** cover: a version on each side of the minimum and of the tested version, a version equal to each, a pre-release of the minimum (below it), a pre-release of a version above the tested one (current), `0.0.0`, an empty string, text with no numbers, a two-part version, build text after `+`, and a model list that lacks either key, which answers `unknown`.
- **A file test** asserts that each of the three files' keys reads as a version that is not unknown, and that the minimum is not above the tested version. See it fail by setting one file's minimum above its tested version.
- **An install status test** gives `install_status_with` an adapter for each of the four answers and asserts the three fields.
- **Existing tests pass unchanged,** including the four `--trust` tests in `codex/run_flags.rs` and `version_precedes_every_usage_read_and_gates_the_subcommand_numerically`.
- **Three live tests,** which send no prompt: `live_claude_installed_version_is_comparable`, `live_codex_installed_version_is_comparable`, and `live_antigravity_installed_version_is_comparable`. Each asserts that the real CLI's `--version` output reads as a version, because a CLI that changes that output would switch the whole feature off without an error. A source build's 0.0.0 passes. The Antigravity one carries `#[serial_test::serial(antigravity)]`.
- **Docs:** four edits to `docs/harness-update-review.md`.
  - §6 has the step that updates the "Last reviewed" row. Add that the same commit sets `tested_version` in the CLI's model list file.
  - In §3, the bullet "A flag Switchboard starts passing" ends "or state the version as Switchboard's minimum in `docs/limitations.md`". Change that ending to raising `minimum_version` in the CLI's model list file.
  - In §3, the "Model catalog" bullet lists what a model launch makes stale. Add the minimum, and the version to raise it to for each CLI, as the alignment doc's "How the versions are kept current" gives it.
  - §6 is a list of what each review records and verifies. Add one step to it, which is the orchestrator's choice and to which the maintainer did not object: on each review of a new CLI version, repeat the check that the CLI's `--version` contacts no network and starts no updater. The step gives its reason: Switchboard runs `--version` on every return to its window, and the check covers only the versions that were installed when it was run. The step also says how the check is run: run `sandbox-exec -p '<profile>' <cli> --version` ten times with the profile below, which ends the process with exit status 137 at its first network call, its first child process, or its first file write outside `/dev`, and expect the version and exit status 0 each time, after `touch` under the same profile has exited with status 137. For Codex, the profile also allows writes under `~/.codex/tmp/arg0-macos`, where each run replaces one temp folder. When `codex` is a launcher that starts Codex's binary as a child, as the npm launcher does on a Node without `process.execve`, the step runs the check on that binary, and the launcher is then not covered by the check.

    ```text
    (version 1)(allow default)(deny network* (with send-signal SIGKILL))(deny process-fork (with send-signal SIGKILL))(deny file-write* (with send-signal SIGKILL))(allow file-write* (subpath "/dev"))
    ```

### Milestone 2. Pass `--trust` to every Codex

#### Goal and outcome

Remove Switchboard's check of Codex's version before it passes `--trust` (decision 4).

- Every Codex turn, resumed turn, and fork gets `--trust` in the folders where a current Codex gets it today.
- No `codex --version` runs before a turn or a fork.
- On Codex 0.168.0 and older, every turn and every fork that gets the flag fails with Codex's own "unexpected argument '--trust'" error, where today they run. In a folder the user marked untrusted, and when Codex's config file cannot be written, Switchboard passes no flag, and those versions keep running.
- The list shows Codex's version exactly as it does today.

#### Implementation

- **The flag follows the folder alone.** `CodexRunFlags::for_run` loses its version parameter, and `trust` is what `should_pass_codex_trust` answers. Its three callers change with it: `CodexAdapter::dispatch`, `create_codex_fork`, and the live tests' helper `live_trust_decision`. `should_pass_codex_trust` and its tests are not touched.
- **Code that goes,** because only the check used it:
  - In `codex/run_flags.rs`: `accepts_trust`, `FIRST_VERSION_WITH_TRUST`, and `SOURCE_BUILD_VERSION`.
  - In `codex/mod.rs`: `codex_version`, its re-export in `crates/harness/src/lib.rs`, and `version_off_async_thread`.
  - In `commands.rs`: the version read in `create_codex_fork`.
- **Codex's version cache does not change (decision 15).** `VERSIONS`, `VersionSlots`, `VersionSlot`, and `version_at` stay as they are, with the folder in the cache's key, and `CodexAdapter::version()` keeps reading the list's version through them.
- **What the removal leaves for the linter and the reader.**
  - In `codex/run_flags.rs`: the `tests` module, which holds nothing once its four tests go, the import of the shared parser that milestone 1 added for `accepts_trust`, and the doc comment on `for_run`, which names the version parameter.
  - In `codex/mod.rs`: the doc comments on `version_at` and on `CodexAdapter::version`, which name `codex_version`, and the lookup of the `codex` binary in `live_trust_decision`.
  - In `commands.rs`: the two comments above the version read in `create_codex_fork`.
  - Nothing in the cache or its tests. The helpers `codex_printing` and `codex_pinned_per_folder` and the imports the cache uses stay in use.

#### Definition of done

- **Nine existing tests go,** each because the check it asserts is gone:
  - In `codex/run_flags.rs`, the four tests of `accepts_trust`: `trust_needs_codex_0_169_0_or_newer`, `an_unreadable_version_counts_as_current`, `a_source_build_counts_as_current`, and `a_pre_release_counts_as_older_than_its_release`. Milestone 1's comparison tests hold the rules for a pre-release and for an unreadable version.
  - In `crates/harness/tests/codex_adapter.rs`: `a_turn_passes_trust_only_to_codex_0_169_0_or_newer_or_an_unreadable_version`, which asserts that a turn on Codex 0.168.0 gets no flag, and `a_turn_reads_the_codex_version_in_its_own_folder`, which asserts that a turn reads the version in its folder to decide the flag.
  - In `desktop/src-tauri/src/commands.rs`, the three tests that assert the same of a fork: `codex_fork_passes_trust_only_to_codex_0_169_0_or_newer_or_an_unreadable_version`, `codex_fork_reads_the_version_of_the_codex_it_launches`, and `codex_fork_reads_the_version_in_the_project_folder`.
- **No other existing test is edited.**
  - The six tests of the cache in `codex/mod.rs` stay as they are: `each_program_path_gets_its_own_cached_version`, `each_folder_gets_the_version_codex_reports_there`, `a_missing_folder_is_read_again_once_it_exists`, `a_read_that_ran_without_a_version_stays_unreadable`, `a_slow_version_read_does_not_hold_up_another_paths_cached_version`, and `concurrent_lookups_of_one_slot_run_one_version_read`.
  - `a_turn_passes_trust_unless_the_user_marked_the_folder_untrusted` and `codex_fork_passes_trust_unless_the_user_marked_the_folder_untrusted` pass a version line to their helpers, `argv_of_a_turn` and `codex_fork_argv`. The helpers keep that argument, and their stand-ins keep answering `--version`.
  - The four live tests that use `live_trust_decision` stay as they are. The helper loses its version read.
- **New tests that nothing reads a version before a run,** with a stand-in that records each run:
  - In `codex_adapter.rs`, a turn runs `codex` once, with `--trust`, and never with `--version`.
  - In `commands.rs`, a fork runs `codex` once and never with `--version`.
- **Docs.**
  - `docs/harness-behavior.md` §3.14: the "Codex versions" paragraph describes the version check, the read in each turn's folder, and what a restart changes. Rewrite it to say that the flag goes to every Codex in the folders that allow it, and that a Codex older than 0.169.0 refuses it, so a turn or fork that gets the flag fails there. In "Guarded by", remove the sentences about the tests of the version gate and about the stand-ins that report 0.168.0, and the sentence "Another fork fixture test checks that the fork reads the version of the program it launches, not the app adapter's." Keep the sentence about the cache's tests, and name the two new tests.
  - `docs/harness-behavior.md` §6 has a dated entry for the 0.165.0 to 0.170.0 review that mentions the check. It stays, as the record of that review.
  - `docs/system-design.md`, under "Process model", says Switchboard "passes `--trust` to Codex 0.169.0 and newer". Change it to every Codex.
  - `docs/limitations.md`, Codex section: the trust entry ends "Switchboard checks the Codex version once for each folder, so restart it after you change which Codex version runs." Remove that sentence. Add one entry that starts with what the user sees: on Codex 0.168.0 or older, turns and forks fail with "unexpected argument '--trust'", and updating Codex fixes it.

### Milestone 3. Read each version again on a return to the window and on Refresh

#### Goal and outcome

Show a CLI's new version after it is updated outside Switchboard, with no restart (decisions 7 and 8).

- When the user returns to Switchboard's window, Switchboard runs each installed CLI's `--version` again, and the list shows the result.
- A click on the list's Refresh button does the same, after everything the click does today.
- Everything else that uses a CLI's version gets the remembered one, as today. That includes the list when it opens and a turn.
- A CLI that updates itself in the background shows its new version the next time the user returns to the window or clicks Refresh.

#### Implementation

- **One adapter method reads again.** Add a `HarnessAdapter` method that runs the CLI's `--version` in Switchboard's own folder and stores the result as the remembered version. Its default returns `version()`, so `MockHarnessAdapter` and the adapters that tests define need no change.
- **What it stores (decision 14).**
  - A read that reported a version stores that version.
  - A read that ran and reported no version stores "read with no version", so a later `version()` runs nothing.
  - A read that does not finish with an answer changes nothing: one that could not start, and one that timed out. The remembered version stays in the state it was in.
  - `fetch_version_in` counts a timeout as a read with no version, which a first read keeps doing. The read-again therefore takes its outcome from `fetch_resolved_version`, which reports a timeout apart.
- **What it returns.** The read-again returns the remembered version as it stands when its attempt ends, and it never fills an empty one. That holds in the three cases where it stores nothing: a read that could not start, a read that timed out, and a read that finished after a later read-again had stored. A Codex read-again whose binary cannot be resolved returns no version, because it has no program path to look a version up by. The install status carries what it returns.
- **How it stores (decision 21).** It runs `--version` while holding no lock, and then swaps in a cell that is already filled. For Claude Code and Antigravity the cell takes the place of the one `cached_version` holds. For Codex it is the cache's entry for that program path in Switchboard's own folder, which one new function beside `version_at` replaces.
  - A `version()` call that has a remembered version therefore never waits for a read-again and never runs `--version`.
  - A first read does what it does today, including the one that a turn of an Antigravity agent makes when nothing is remembered.
  - `version_at`, the cache's types, and the cache's tests are not edited.
- **An older read-again never replaces a newer one's result.** Each read-again takes a number when it starts, and stores its result only if no read-again with a later number has stored. For Codex the number comes from one counter for the adapter, and not from one for each program path.
- **The install status command reads again when asked (decision 20).** `get_harness_install_status` gains an optional argument.
  - With it, the status is built in today's order: the `PATH` snapshot, the probe, the version, and the revision check. The version is what the read-again returns, where it is what `version()` returns today.
  - A CLI that the probe does not find is not read.
  - Without the argument, the command does what it does today. `install_status_with` and `install_status_for` keep their signatures.
- **The store gains a refresh that reads again.** It is `refreshHarnessAvailability`'s loop with the argument sent on every attempt. It therefore obeys the same generation rule, and it asks again, as that function does, when a `PATH` change supersedes it. The store's existing functions do not change, and an ordinary refresh sends no such argument.
- **Two callers ask for it.**
  - `refreshOnReturn` in `App.svelte`, on each return to Switchboard (decision 23).
  - `recheck()` in `HarnessStatusList.svelte`, the Refresh button's handler (decisions 8 and 26). The click first does what it does today: the store's `recheckHarnessAvailability` re-reads the `PATH` and ends with an ordinary refresh, and the button is released. `recheck()` then asks for the refresh that reads again, without waiting for it, where it starts the sign-in checks.
  - The list's refresh when it mounts and on `visibilitychange` stays an ordinary one, so opening the list reads no version again. `SettingsView.svelte` is not touched.
- **What a Refresh click shows.** The rows read "Checking…" during the `PATH` re-read and then show each CLI's remembered version, and the button returns to "Refresh", all as today. Each row's version then changes when that CLI's read returns, about 80 ms later at the measured medians. The row's message, its Update button, and the dot, which milestones 4 and 5 add, follow the version and change with it. A CLI whose `--version` hangs keeps its remembered version in its row.
- **Launch needs no change.** The refresh that `App.svelte` asks for when the window loads is the first read of each version.
- **What this costs.** A return fires both `focus` and `visibilitychange`, so two sets of reads can run, and a Refresh click runs one set after its `PATH` re-read. A refresh that a `PATH` change supersedes runs its set again, up to three sets. Each set runs the three `--version` commands at once on background threads: about 80 ms at the measured medians, about 430 ms on a first run, and 12 seconds when one hangs. Nothing waits for a set except the refresh that asked for it. None of the three `--version` commands contacts the network or starts an updater, and each `codex --version` run replaces one small temp folder under `~/.codex`, as "What this plan rests on" records.

#### Definition of done

- **Adapter tests,** one set for each CLI, with a stand-in whose `--version` output can change and which records each run:
  - `version()` returns the first output again after the output changes, and runs nothing.
  - A read-again returns the second output, and `version()` then returns it.
  - While a read-again is held inside a stand-in that waits for a file, `version()` returns the earlier version. The test bounds its own wait, so a `version()` that waits fails the test and does not hang it.
  - After a read-again whose stand-in reports no version, `version()` reports none and runs nothing.
  - Three tests assert what a read-again returns when it stores nothing, one for each case under "What it returns":
    - `a_read_again_that_could_not_start_returns_what_was_remembered`. The remembered version is returned and is what it was. When nothing was remembered, the read-again returns nothing and fills nothing, and a later `version()` reads the version once the binary exists.
    - `a_read_again_that_timed_out_returns_what_was_remembered`. `version()` then returns the same version and runs nothing. The test shortens the read's time limit, so it does not wait 12 seconds.
    - `a_read_again_that_finished_after_a_later_one_returns_the_later_version`. A read-again that starts first and finishes last returns the version the later one stored, and does not replace it.
- **Command tests** in `commands.rs`, with a stand-in that records each run:
  - A status built with the argument carries the new version and its standing. A status built without it carries the remembered version and runs nothing.
  - A status built with the argument while the CLI's read times out carries the remembered version and its standing.
  - A CLI that is missing when a status is built with the argument is not run. Once it is installed, the next status built without the argument carries its version.
  - A status built with the argument while the `PATH` changes is provisional, as `a_probe_that_straddles_a_path_change_is_reported_as_provisional` asserts of one built without it.
- **New store tests** in `harnessAvailability.svelte.test.ts`: the refresh that reads again sends the argument for each CLI and writes the replies, an ordinary refresh sends none, and a reading refresh that a re-read of the `PATH` supersedes has its replies dropped and asks again with the argument.
- **New window tests** in `App.test.ts`, beside "notices a folder that vanished while the app was in the background, on window focus": a `focus` event asks for each CLI's status with the argument, and so does a `visibilitychange` to visible while the list is not on screen.
- **New list tests** in `HarnessStatusList.test.ts`:
  - A click on Refresh asks for each CLI's status with the argument, after the `PATH` re-read and the ordinary refresh, and the row ends with the version that reply carries.
  - While those replies are held open, the button is enabled again and the row shows the remembered version.
  - The list asks for no status with the argument when it mounts or on a `visibilitychange` to visible.
- **Existing tests pass unchanged,** including the store's tests, the list's tests, and the project creation tests.
- **Docs.**
  - `docs/harness-behavior.md` §1 says "Probes refresh on mount and on window refocus (`visibilitychange`)". Add that a return to the window also reads each installed CLI's version again.
  - The **Refresh** paragraph of the same section says the button discards the cached `PATH` and re-reads it. Add that the button then reads each installed CLI's version again.
  - The doc comment on `HarnessAdapter::version` calls the version display-only and best-effort. Add what the list decides from it, and name the method that reads it again.

### Milestone 4. Show when a CLI is behind: the rows and the dot

#### Goal and outcome

Show where each CLI stands in its row and on the gear.

- A row below the minimum shows the warning, and a row below the tested version shows that an update is available. The other rows look as they do today.
- The gear shows a dot while any row is below the minimum or below the tested version, in the sidebar header and in the title bar. Those are the rows that get the Update button in milestone 5.
- While the dot shows, a click on the gear opens Settings at the Agents page. The keyboard shortcut and the command palette open the page last viewed.

#### Implementation

- **One answer from the store.** The `harnessAvailability` store exposes, for a CLI, whether it is behind. A CLI is behind when its binary state is `available` and its `version_standing` is `below_minimum` or `below_tested`. The row and the gear read that answer, so the dot does not depend on the list being on screen. The store treats a `version_standing` it does not know, or a status without one, as `unknown`.
- **A CLI that is behind stays available.** Nothing that gates agent creation reads the new answer.
- **The row.** `HarnessStatusList.svelte` shows the message for each state in the alignment doc's table, which it picks by the status's `version_standing`. The warning names the installed version and the minimum, and the other message names the tested version. The wording is example wording. Put it in one module, as `desktop/src/lib/updateCopy.ts` does for Switchboard's own updater, so that tests assert on states and not on sentences.
- **The dot.** `SettingsButton.svelte` takes a prop that shows the dot, and both places that render it pass the store's answer: `ProjectsSidebar.svelte` and the title bar in `App.svelte`. `desktop/src/lib/components/ui/` has a `StatusDot` primitive. The button's accessible name also says that a CLI update is available, so the dot is not the only signal.
- **The gear click.** `App.svelte` gives both gear buttons one handler: `openSettingsAt("agents")` while the dot shows, and `toggleSettings()` otherwise. The shortcut and the command palette keep calling `toggleSettings()`.
- **Switchboard's own Update button** (`UpdateControl.svelte`) is not touched.

#### Definition of done

- **`HarnessStatusList.test.ts`** covers each row of the alignment doc's table: both messages, no message when current, no message when unknown, and "Not installed". It also covers a row that is still checking and one whose check failed, which show no message.
- **`App.test.ts`** covers:
  - The dot on the sidebar's gear and on the title bar's gear, and no dot when every CLI is current.
  - The dot going away after a refresh on return reports every CLI current.
  - A gear click that opens the Agents page while the dot shows and the last-viewed page otherwise.
  - The shortcut and the palette opening the last-viewed page while the dot shows.
  - The dot beside Switchboard's own Update button when both apply.
- **New store tests** in `harnessAvailability.svelte.test.ts`: the answer for each `version_standing`, for a CLI that is not installed, and for a status with an unknown `version_standing` or none.
- **A CLI below its minimum can still get an agent:** `harnessAvailability.svelte.test.ts` asserts that it stays among the installed CLIs and that its `binary` state stays `available`, which is all that `CreateAgentForm.svelte` reads.
- **`harness-status-columns.browser.test.ts`** asserts the row's columns still line up at the list's narrow and wide widths with a message in a row.
- **Existing tests pass unchanged.**
- **Screenshots:** the seven `m4-` states under "Screenshots for the maintainer", taken after this milestone's commit.
- **Docs.**
  - `docs/harness-behavior.md` §1 says there is "no "update available" detection", because the CLIs update or notify on their own and a comparison with a remote latest version is a burden Switchboard does not take on. Replace it with what the list compares and against what, and keep the point that Switchboard asks no remote service for a latest version.
  - The header comment of `HarnessStatusList.svelte` says the same as §1 and says the list never interrupts. Rewrite it.
  - `docs/system-design.md` §2, "Authentication policing", says status is shown in exactly two opt-in places and never during work. Add the dot as status shown during work.
  - `README.md`, "Requirements", says "Switchboard's welcome screen shows which of them it found." Add that it also says when one needs an update. Keep it to one sentence.
  - `docs/user-guide.md` has no passage about the list, the gear, or Settings → Agents. Add a short one under "Projects and agents" that says where the list is and what the dot means. It also says that a CLI's new version shows once the user returns to Switchboard or clicks Refresh.

### Milestone 5. The Update button

#### Goal and outcome

Let a user start a CLI's own update from its row.

- A row that is below the minimum or below the tested version has a filled Update button.
- A click opens Terminal or iTerm and runs the CLI's `update` command there, on the binary Switchboard finds at the click, by its full path.
- When the terminal cannot be opened, the row shows the error and the command that was attempted, with a button to copy it.
- After the update, returning to Switchboard shows the new version, and the button and the dot go away when no row needs them.

#### Implementation

- **The command's tokens come from the adapter.** Add a `HarnessAdapter` method that returns the update command as tokens: the path `resolve_binary` returns for the adapter's binary, then `update`. Its default returns none, as `MockHarnessAdapter` does. This keeps the knowledge of each CLI's command in the harness crate, where `interactive_resume_command` is.
- **A command starts the update and returns what it attempted (decision 9).** Add a Tauri command that takes only the CLI's kind. It builds the command's text in Rust from the adapter's tokens, quoted with the helpers the resume command uses in `agent_session_info_impl`, and opens the terminal with `terminal_resume_argv` and `run_open_argv`, as `resume_agent_in_terminal` does.
  - The command's text has no `cd`, so the terminal runs it in the folder it opens in, as the alignment doc says.
  - The window never sends a command to run, and the install status carries none.
  - When the terminal cannot be opened, the rejection carries the error's text and the text of the command that was attempted. When the CLI cannot be found, it carries the error alone.
  - `terminal_resume_argv` and `run_open_argv` keep their names and their script's text, which an existing test asserts.
- **The command does not look at running turns.** `resume_agent_in_terminal_impl` refuses a busy agent, and the update command has no such check.
- **The button.** The row shows a primary `Button`, the variant "Add project" uses on the welcome screen, in the column that holds "Setup guide" today. An installed row shows its sign-in state in that column too, so the button and a sign-in hint have to fit there together.
- **A failure.** When the command rejects, the row shows the error's text and the attempted command with a `CopyButton`, below the row's message. Where they sit within the row is the implementer's choice.
- **The prompt's text (decision 10).** `desktop/src-tauri/Info.plist` sets `NSAppleEventsUsageDescription` to "Switchboard opens a terminal window to resume an agent's session." Reword it to cover running a CLI's update. No script checks the string.

#### Definition of done

- **Rust tests** cover:
  - The command is the binary's full path followed by `update`, for each CLI.
  - A path with a space and one with a single quote each stay one shell word.
  - The Terminal and iTerm forms.
  - A CLI that cannot be found returns an error and no command. The test gives the adapter a bare name that is on no `PATH` folder, because `resolve_binary` returns an absolute path without checking that its file exists.
  - A launch that cannot be built, such as one for a terminal app Switchboard does not support, returns the error together with the command's text.
  - The command is built while an agent of that CLI has a turn running, and the turn keeps running.
  - No test runs the command.
- **`HarnessStatusList.test.ts`** covers: the button in both states that need it and in no other, a click that calls the command with the CLI's kind, and a rejected call that shows the error and the command the rejection carries, with a copy button.
- **`harness-status-columns.browser.test.ts`** asserts the columns still line up with the button, with the failure text showing, and for a row that is behind and signed out.
- **Existing tests pass unchanged.**
- **Screenshots:** the five `m5-` states under "Screenshots for the maintainer", taken after this milestone's commit.
- **An agent reads the reworded string** from `desktop/src-tauri/Info.plist` with `plutil -extract NSAppleEventsUsageDescription raw`.
- **The maintainer's steps 6, 7, and 9** check the real terminal.
- **Docs.**
  - `docs/limitations.md`, "All CLIs": add one entry that the Update button installs the CLI's newest release and runs in the terminal's folder, so a version that a version manager picks for one project may not be the one updated. It also says that on a Codex older than 0.126.0 the button starts a Codex session and updates nothing.
  - `docs/limitations.md`, Codex section: the entry "Codex models depend on your plan and CLI version" says "Update Codex first". Add that Settings → Agents shows when Codex is too old.
  - `docs/user-guide.md`: add the Update button to the passage from milestone 4.
  - `docs/harness-behavior.md` §1: add the Update button and what it runs.

### Milestone 6. Add the warning to a failed turn's text

#### Goal and outcome

Save a warning with a turn that fails while its CLI is below the minimum (decision 6).

- A started turn that fails while its agent's CLI is below the minimum gets the warning as a line of its own after its failure text.
- The line is saved with a message's turn, as the CLI's error is today. It shows after the CLI is updated, and after a restart wherever the turn's error shows after a restart today. When the journal write reports an error, both can be lost after a restart. They are not always lost, because a write can report an error after the record is written.
- A failed compaction and a failed context breakdown show the line in the window until a restart, as they show their error today. An MCP `wait_send` on a failed compaction returns it with the error.
- An agent that reads the turn through the MCP server gets the line, and so does the note that a forward of an idle agent sends when that agent's latest journaled turn failed. A forward that is waiting on the turn when it fails is not sent, as today.
- A failed turn whose CLI is not below the minimum, a cancelled turn, and a message that fails before its turn starts are as they are today.

#### Implementation

- **One adapter method returns the line or nothing (decision 13).** Add a `HarnessAdapter` method with a default that returns nothing, so `MockHarnessAdapter` and the adapters that tests define need no change. Each of the three adapters answers from the version it remembers and the minimum it carries from milestone 1. It returns the line when milestone 1's comparison places that version below the minimum. It returns nothing for every other answer of the comparison, for a version that is not remembered yet, and for an adapter with no versions.
- **The method starts no process, does no I/O, and never waits.**
  - Claude Code and Antigravity read their remembered cell without filling it. The method therefore returns nothing while a first read is running, and answers for the earlier version while a read-again is running.
  - Codex keeps one new field that holds the version for this method, and the method reads only that field. Two writes reach the field. A read-again writes it when it stores. `version()` writes what it returns, including when it returns nothing, only if no read-again has stored since that `version()` call began. Neither holds a lock on the field during a `--version` run. The cache and its tests are not edited.
  - One limit follows, and no code handles it. After the `PATH` changes to a different Codex binary, the field can hold the previous binary's version until a read of the new binary finishes and writes it, and a read of the previous binary that finishes later can write its version back. A Codex turn that fails in between can carry the warning for the previous binary, or lack the warning. The `PATH` that Switchboard searches changes at three moments while the app runs: when its read of the login shell's `PATH` finishes after launch, when a retry of a failed read succeeds, and when the user clicks the list's Refresh button.
  - An Antigravity turn reads the version itself when nothing is remembered, as today, so its failure always has a reading.
- **One function in the harness crate holds the wording,** beside milestone 1's comparison. It takes the CLI's name and the installed version, and says the three things the alignment doc commits to. The wording is example wording.
- **The dispatcher adds the line at three points in `drain_turn` (decisions 13 and 22).** `run_turn` hands `drain_turn` the adapter. One helper takes a failed outcome and the adapter's answer, and returns the outcome with the line after the message and one line break. The failure's kind does not change. When the message is empty, the line is the whole message.
  - **The adapter's own failed `TurnEnd`.** `drain_turn` edits the event's outcome after its cancellation check and before the journal write. Everything that receives the outcome then carries the same text: the journal's record, the waiters' result, the outcome kept for a later wait, and the event sent to the window.
  - **A session locator that cannot be saved, and a stream that ends with no terminal event.** `drain_turn` builds each of these outcomes with the line before it calls `synthesize_terminal`.
  - The call to the adapter returns at once, so it adds no wait to the three points. The journal write at each point stays synchronous, as today.
- **No kind of turn is excluded.** A compaction and a context breakdown pass through the same points. Neither writes to the journal, and the dispatcher's own waiters on them are answered `Idle` when the stream ends, as today. Whatever reads their `TurnEnd` event gets the text with the line: the window, and the app's ledger, which answers an MCP `wait_send` on a compaction with it.
- **What is not touched:** the four points in `run_turn` where a message fails before its turn starts, the cancelled terminal, the window, the MCP server, and the MCP server's instructions.

#### Definition of done

- **Adapter tests,** one set for each CLI, with a stand-in whose `--version` output can change and which records each run:
  - The method returns the line when the remembered version is below the minimum, and the line names the CLI and that version.
  - It returns nothing when the version is at the minimum, above it, below the tested version only, unreadable, or 0.0.0, when no version is remembered yet, and for an adapter with no versions.
  - It runs nothing: the stand-in records no run from the method, also when no version is remembered.
  - It returns while a version read is running. With a first read held inside a stand-in that waits for a file, it returns nothing. With a read-again held the same way, it answers for the earlier version. The test bounds its own wait, so a method that waits fails the test and does not hang it.
  - After a read-again stores a current version, it returns nothing.
  - Four tests assert the rule for writes to Codex's field:
    - `codex_warning_follows_a_read_again_that_stored`. After a read-again stores a version below the minimum, the line names that version.
    - `codex_warning_follows_a_version_call_when_no_read_again_has_stored_since`. After `version()` returns for a program path it had not read, the line names that version.
    - `codex_warning_ignores_a_version_call_that_began_before_a_read_again_stored`. A first read is held inside a stand-in that waits for a file, a read-again stores another version, and the first read is released. The line names the read-again's version.
    - `codex_warning_is_unchanged_by_a_read_again_that_stored_nothing`. After a read-again that could not start, one that timed out, and one that finished after a later one, the line is what it was.
- **Dispatcher tests** in `crates/dispatcher/tests/dispatcher_with_mock.rs`, with a `MockHarnessAdapter` that a new setter gives a line:
  - At each of the three points, the journal's outcome record, the `TurnEnd` event, and an awaited send's result carry the same message: the failure's own text, a line break, and the line. At the adapter's own `TurnEnd` and at the locator failure, a wait that arrives while the turn is still draining its stream gets the same message.
  - The failure's kind is the same with and without the line.
  - A failed compaction and a failed context breakdown carry the line in their `TurnEnd` event. The journal holds no record of them, and the dispatcher's own waiters on them get `Idle`, as `a_failed_compactions_waiters_resolve_idle_at_drain` asserts today.
  - No line is added to a completed turn, to a cancelled turn, to a turn whose failed terminal arrives after a cancel, or at any of the four points where a message fails before its turn starts.
  - With a mock that returns nothing, each failure's message is what it is today.
  - A failure with an empty message carries the line alone.
- **A reader test** in `desktop/src-tauri/src/ops/tests.rs`: a wait on a send whose turn failed returns both lines, and a conversation read of that project returns both lines as the turn's reason.
- **Existing tests pass unchanged.** The dispatcher's existing tests use a mock that returns no line.
- **Screenshots:** the three `m6-` states under "Screenshots for the maintainer", taken after this milestone's commit. This milestone changes no code in the window, so the images show how the window already renders a failure text with two lines.
- **Docs.**
  - `docs/harness-behavior.md` §2 says every failed turn renders "the verbatim `turn.error` message". Add the line: when Switchboard adds it, that it is saved with the turn, and which failures get none.
  - `docs/system-design.md` §2, "Authentication policing": add the warning on a failed turn beside the dot that milestone 4 adds.
  - `docs/user-guide.md`: add what the warning on a failed turn means to the passage from milestone 4.
  - `docs/limitations.md`, "All CLIs": add one entry that starts with what the user sees, a line after a failed turn's error that says the CLI is older than Switchboard supports. It says the line can be on a failure with another cause, that it stays on the turn after the CLI is updated, and that a message that fails before its turn starts gets none.
  - The doc comment on `synthesize_terminal` says a real adapter `TurnEnd` is forwarded verbatim, and the doc comment on `FailureKind::UsageLimit` says its message is the harness's own text, kept verbatim. Add the line to each.
  - The doc comment on `HarnessAdapter::version`, which milestone 3 extends: add that a failed turn's warning is decided from the remembered version.

### Seeing each state in the running app

The real CLIs on the maintainer's Mac are current, so a dev instance runs with stand-ins. The recipe keeps Switchboard from finding a real CLI in two ways: the scratch folder is first on the launch command's own `PATH`, which the fallback uses, and it is first on the `PATH` that the login shell reports, through `ZDOTDIR`. The recipe needs zsh as the login shell.

- **The scratch folder is under the home folder,** because the macOS folder picker does not show `/tmp`.
- **The port picks the dev configuration folder,** `~/Library/Application Support/switchboard-dev-<port>`, for every port except 1420, whose folder is `switchboard-dev`. Choose a port other than 1420 whose folder does not exist yet, so the first run starts with no projects. The recipe's second line prints that no folder exists for the port, and it does not check whether a process is listening on the port. If it prints nothing, choose another port.

```sh
port=1437
test ! -e "$HOME/Library/Application Support/switchboard-dev-$port" && echo "no dev configuration folder for port $port"
scratch=$(mktemp -d "$HOME/switchboard-cli-standins.XXXXXX")
mkdir -p "$scratch/bin" "$scratch/zdot" "$scratch/project"
printf 'export PATH="%s/bin:/usr/bin:/bin:/usr/sbin:/sbin"\n' "$scratch" > "$scratch/zdot/.zshrc"
cat > "$scratch/bin/standin" <<'EOF'
#!/bin/sh
# A stand-in for a harness CLI. It reads and writes only the files beside it.
dir=$(dirname "$0")
name=$(basename "$0")
case "$1" in
  --version) cat "$dir/$name.version" ;;
  update) cp "$dir/$name.updated" "$dir/$name.version" && echo "stand-in $name is now $(cat "$dir/$name.version")" ;;
  *) echo "stand-in $name: this turn fails on purpose" >&2; exit 1 ;;
esac
EOF
chmod +x "$scratch/bin/standin"
for name in claude codex agy; do cp "$scratch/bin/standin" "$scratch/bin/$name"; done
echo '2.1.358 (Claude Code)' > "$scratch/bin/claude.version"
echo '2.1.358 (Claude Code)' > "$scratch/bin/claude.updated"
echo 'codex-cli 0.160.0' > "$scratch/bin/codex.version"
echo 'codex-cli 0.177.3' > "$scratch/bin/codex.updated"
echo '1.5.20' > "$scratch/bin/agy.version"
echo '1.5.25' > "$scratch/bin/agy.updated"
PATH="$scratch/bin:$PATH" ZDOTDIR="$scratch/zdot" make dev DEV_PORT=$port
```

| State | How to produce it |
| --- | --- |
| Below the minimum, with the warning | Codex starts there. |
| Below the tested version | Antigravity starts there. |
| Current | Claude Code starts there. |
| Unknown | Write `codex-cli 0.0.0` to `codex.version` and return to the app. |
| Not installed | Delete `$scratch/bin/claude` and return to the app. |
| Refresh reading a version | In a terminal, run `(sleep 20; echo 'codex-cli 0.170.0' > "$scratch/bin/codex.version") &` and return to the app within 20 seconds. Once they have passed, click Refresh in the list. Codex's row changes from 0.160.0 to 0.170.0 at the click, and not before. |
| The dot | Create a project in `$scratch/project`, so the sidebar and its gear show. |
| The warning on a failed turn | Send any message to the project's Codex agent while Codex's row shows 0.160.0. The turn's error ends with the warning on a line of its own. |
| The warning staying after an update | Click Update on Codex's row and return to the app. The failed turn keeps its warning, and a turn that fails afterwards gets none. |
| The warning after a restart | Quit Switchboard and run the recipe's last line again. The failed turn's "Failed" row holds both lines. |
| The Update button | Click it on Codex's row. The terminal runs the stand-in's `update`, which copies `codex.updated` over `codex.version`. |
| The Update button's failure | Choose iTerm in Settings → General → External Apps on a Mac without iTerm, and click Update. The terminal is expected to fail to open there, which is unverified. |

### Who runs each check

| Check | Who |
| --- | --- |
| The comparison's rules, the two keys, and the answer on the install status | Automated: the Rust tests of milestone 1. |
| `--trust` on every Codex run, and no version read before a turn or a fork | Automated: the Rust tests of milestone 2. The live Codex tests run before the pull request merges. |
| A version read again when the user returns to the window or clicks Refresh | Automated in jsdom and in Rust. The real `focus` event is the maintainer's step 7. No step clicks Refresh, and the states table above says how to see that read in the running app. |
| Each row state and the dot | Automated: `HarnessStatusList.test.ts`, `App.test.ts`, and the browser test. The maintainer confirms their look from the screenshots. |
| The warning on a failed turn | Automated: the adapter tests, the dispatcher tests, and the reader test of milestone 6. The maintainer confirms its look from the screenshots, and steps 5, 7, 8, and 10 show it in the running app. |
| The Update command's text | Automated: the Rust tests of milestone 5. |
| The terminal opening and running the command | The maintainer's step 6. |
| The Update button's failure text | Automated in jsdom. The maintainer confirms its look from the screenshots. The real failure is the maintainer's optional step 11. |
| The screenshots | The implementer takes them after milestones 4, 5, and 6, and the maintainer reviews them. |
| The reworded prompt string | An agent reads it from `Info.plist`. Seeing it in a prompt is unverified: under `make dev`, macOS is expected to attribute the request to the terminal that started `make dev`, and a bundled build asks only on first use. |
| The real CLIs still work | An agent runs the live tests, as "Before the pull request merges" says. |
| A real update | Nobody, under decision 11. |

### The maintainer's steps

The maintainer confirms the look from the screenshots. These steps check what a screenshot cannot show: the real terminal, the return to Switchboard, and the warning staying on its turn through an update and a restart.

The implementer runs the recipe's lines up to the last one, checks each stand-in's `--version` by its absolute path, and gives the maintainer the last line as one command, with the scratch folder's path and the port written out.

**Click Update only after steps 2 and 3 pass.** A row that shows a real CLI's version means Switchboard found the real CLI, and a click there would update it. The window shows the update command only after a failed launch, so before a click these two steps confirm the `PATH` the command is built from and the row's version.

1. Run the command. Switchboard opens on its welcome screen.
2. In the terminal that ran the command, find the line `resolved harness PATH`. Its path starts with the scratch folder. If the line is missing or its path starts elsewhere, quit Switchboard and click nothing.
3. Read the list. Codex shows 0.160.0 with the warning and an Update button, Antigravity shows 1.5.20 with the update-available message and an Update button, and Claude Code shows 2.1.358 with neither. The real Codex and Antigravity were 0.177.3 and 1.6.6 on 2026-12-30. The real Claude Code was 2.1.358, the same as its stand-in, so only the other two rows tell a stand-in from a real CLI, and they are the two rows with a button.
4. Create a project in the scratch folder's `project` folder. The gear has a dot, and a click on it opens Settings at the Agents page.
5. Go back to the project and send a message to its Codex agent. The turn fails with the stand-in's error, and the warning about the old CLI is on a line of its own after that error.
6. Open Settings → Agents and click Update on Codex's row. If macOS asks, allow it. A terminal window opens, runs a command that starts with the scratch folder's path, and prints that the stand-in is now 0.177.3.
7. Return to Switchboard. Codex's row shows 0.177.3 and no button. Go back to the project: the failed turn still has its warning, and the gear still has its dot, because Antigravity is still behind.
8. Send the Codex agent another message. The turn fails with the stand-in's error and no warning.
9. Open Settings → Agents, click Update on Antigravity's row, return to Switchboard, and go back to the project. The dot is gone.
10. Quit Switchboard and run the command again, then open the project. The first failed turn shows "Failed" with the stand-in's error and the warning, and the second shows no warning.
11. Optional, on a Mac without iTerm: choose iTerm in Settings → General → External Apps, write `codex-cli 0.160.0` back to `codex.version`, and click Update. The row shows the error and the command with a copy button.

Afterwards the implementer deletes the scratch folder and the dev configuration folder for that port.

### Before the pull request merges

- **Run `make check`.**
- **Run `make test-live`,** because milestone 2 changes the arguments of every real Codex turn and fork, and milestones 1 and 3 read each real CLI's `--version` output. It needs the signed-in CLIs and spends a little quota, so an agent on the maintainer's Mac runs it, in the background with a `timeout` that covers the whole run, and not at the same time as the offline suite. The three new live tests and the four live tests that use `live_trust_decision` are the ones this change adds or touches.
- **Compare the "Last reviewed" table in `docs/harness-update-review.md` on `origin/main` with this plan's table,** after a fetch, and stop and report if they differ.
- **Compare the six values in the model list files with the alignment doc's table,** because the file test checks only that they read as versions and are in order.
- **Make the changes to the look that the maintainer asked for** as one follow-up, reviewed once, and retake the screenshots it affects.
- **Attach the screenshots** in `.pr-evidence/cli-minimum-versions/` to the pull request.
- **Get the maintainer's answer to decision 11,** and list in the pull request's description what stayed unverified.
