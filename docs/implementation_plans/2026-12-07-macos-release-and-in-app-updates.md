# macOS release and in-app updates

**Status:** implemented (all milestones complete as of 2026-12-10) · **Created:** 2026-12-07

This plan makes Switchboard installable without building it. A person downloads `Switchboard.dmg` from this repository's GitHub Releases, drags the app to Applications, and opens it. When a newer release exists, the running app downloads it and shows an Update button. Clicking the button installs the release and restarts the app. When the maintainer starts the release workflow on GitHub with a version number, the workflow builds the release, signs it with an Apple Developer ID, notarizes it, checks it, and publishes it.

This plan replaces milestones 2 to 5 of [macOS Release and Distribution](2026-05-30-macos-release-distribution.md), which were never built. Milestone 1 of that plan, the separate config directories for development and installed builds, is implemented and stays as it is. The design being implemented is the "Distribution: signed native binaries" part of [system design](../system-design.md) section 10.

Read the repository's [working rules](../../AGENTS.md) and [UI conventions](../ui-conventions.md) before starting.

## Outcomes

- **Install.** The README links to `https://github.com/shane-kercheval/switchboard/releases/latest/download/Switchboard.dmg`. The download runs on Apple silicon Macs. The first time a downloaded copy is opened, macOS asks once whether to open an app downloaded from the internet. That confirmation is normal for every notarized download.
- **Update.** An Update button appears to the left of the settings icon once a newer release has been downloaded and verified. Clicking it installs the release and restarts Switchboard. The button is disabled while any agent, workflow, or forward is active, so an update never cancels work.
- **Permissions carry over.** A user approves Keychain access, notifications, and control of Terminal once. Later releases do not ask again, because every release is signed with the same Developer ID.
- **Release.** The maintainer starts the release workflow from the repository's Actions tab and types the version number. The run publishes the release. With "Keep as draft" checked, it leaves a draft, which the maintainer tests and then publishes.
- **Build from source.** `make deploy` keeps working for contributors. A build from source never checks for updates.

## Terms

- **Release build:** a build made by `make release-build`: for Apple silicon, signed with a Developer ID, and able to update itself.
- **Source build:** any other build, such as `make deploy` or `make dev`.
- **Update archive:** `Switchboard.app.tar.gz`, the compressed app bundle that an installed app downloads. Its signature file is `Switchboard.app.tar.gz.sig`.
- **Update manifest:** `latest.json`, a small file on each release that gives the release's version, the URL of its update archive, and the archive's signature.
- **Update key:** the key pair that signs update archives. It is separate from the Apple certificate. The app holds the public key and refuses an archive that the private key did not sign.
- **Active work:** what `app_has_active_work` in `commands.rs` reports, which is the check Quit and an update share: a registered workflow run, a registered forward, or what `Dispatcher::has_any_pending_work` reports, which is any agent the dispatcher holds with a turn running, starting, or queued, and any agent whose actor is closing.
- **Work intake:** a value this plan adds that says whether the app accepts new work. While it is not open, the app refuses to start a turn, a workflow run, or a forward.

## Decisions

| Decision | Reason |
| --- | --- |
| Releases are GitHub Releases on this repository, and the README is the download page. | The repository is public, so GitHub serves the DMG, the update archive, and the update manifest without any other hosting. |
| Releases are built for Apple silicon only. | Every release is tested on Apple silicon. No Intel Mac is available to test an Intel build on. |
| Updates use Tauri's updater plugin, called from Rust. | The plugin already verifies signatures and swaps the app bundle. Calling it from Rust keeps the logic in `*_impl` functions that tests can reach, and needs no JavaScript package or capability entry. |
| Only release builds update themselves. | Installing a release over a source build would replace a developer's own build with a different one. |
| The app downloads an update when it finds one and installs it only when the user clicks. | The button then means "ready now", and the app never restarts without being asked. |
| The app installs an update only when there is no active work. | An update then never cancels work, and the app needs no dialog that asks permission to cancel it. |
| While Switchboard replaces the app and restarts, it starts no new turn, workflow run, or forward. | Work that arrived during the install would otherwise run for a few seconds and be cancelled by the restart. |
| An install never refuses a turn that was running or queued, or a workflow run that was registered, when its first check for active work began. The same holds for a forward, except one whose message is composed and not yet sent. | A queued message is not saved until its turn starts, so a queued message that is refused is lost. |
| The maintainer releases by running the release workflow on GitHub with a version number. The run sets the version, builds, signs, checks, and publishes the release. | A release is then one action, taken in a browser. |
| The release workflow has two jobs. One compiles with no secrets, and the other holds the keys, signs, checks, and publishes. | Code that runs during compilation, such as a dependency's build script, cannot read the signing keys or publish a release, because each job runs on its own machine. |
| Each job sets the version in its own checkout with `make set-version` and commits nothing. The release's tag points at the run's commit of `main`, whose `Cargo.toml` keeps the version last committed by hand. | `main` accepts changes only through a reviewed pull request, and nothing in the build reads the commit. |
| The run creates the release only after the signature and notarization checks pass, and GitHub creates the tag when the release is published. | A failed run, or a draft that is never published, leaves no tag. |
| Each run deletes the drafts of its own version and of lower versions before it creates the release, and never changes a published release. | Starting the workflow again with the same version is then the one recovery for a run that failed or was cancelled before it published the release, and for a draft that will not be published. No older draft remains that, if published, would become the latest release in place of a newer one. |
| The run publishes the release unless "Keep as draft" is checked, which leaves a draft for the maintainer to publish. | Installed apps read the manifest from the latest published release, so a draft lets the maintainer test the DMG before any app is offered the update. |
| After publishing, the run fails unless `releases/latest` serves the new version's manifest and its update archive, and its message says that the release is published and the workflow must not be started again. | Those are the requests installed apps make, and a restart with the same version would be refused. |
| The signing keys are secrets of a GitHub environment that accepts only runs on `main` and has no required reviewer. | Pull requests from forks and workflows on other branches never receive the keys, and code reaches `main` only through a reviewed pull request. |
| Anyone with write access to the repository can start a release. | A run releases only what is on `main`. |
| A release requires the `hygiene` workflow to have passed on the run's commit of `main`, and the run does not run the tests again. | The release builds that commit with only the version changed. |
| The release job verifies the update signature with Node's built-in cryptography, not `minisign`. | Installing `minisign` would add a program from outside the lockfile and the pinned toolchains to the job that holds the keys, and Node is already there to run the Tauri CLI. |
| The release workflow restores no build cache and pins every action to a commit. | Nothing that another workflow run wrote should be able to reach a signed binary. |
| The job that holds the signing keys runs no compiler and no dependency's install or build script. It installs only the packages in the pnpm lockfile and the Node, pnpm, and Rust versions that the repository pins. | Any program that runs in that job can read the keys. |
| A private draft build updates itself to the first published release before the README links to that release. | The updater that users receive is then one that has completed an update, and a failed check leaves time to delete the release before the README sends anyone to it. |

## Who does what

If you are an agent implementing this plan, you write the code, scripts, workflow, and docs. You do not create or read signing keys, change the repository's settings, add secrets, push tags, run the release workflow, or publish releases. Those steps belong to the maintainer. Where a check in a milestone needs one of them, prepare everything else, give the maintainer the exact commands, and do the read-only checks yourself.

The maintainer does this setup once, in this order:

1. Create a Developer ID Application certificate in the Apple Developer account, install it in the login keychain, and export it together with its private key as a password-protected `.p12` file. To read the certificate's name, run `security find-identity -v -p codesigning` and copy the quoted text that starts with `Developer ID Application:`.
2. Have an app-specific password for the Apple ID, labeled "Switchboard notarization". Notarization from the Mac and from GitHub both use it, and Apple's notary service accepts it in place of the account password. The maintainer created it for milestone 2.
3. Generate the update key with `pnpm --dir desktop tauri signer generate -w ~/.tauri/switchboard-updater.key`, and set a password. The public key goes into `tauri.release.conf.json` in milestone 2.
4. Store the `.p12` file and its password, the update key's private file and its password, and the app-specific password in a password manager. If the update key is lost, installed apps can never accept another update, and every user has to download a new DMG by hand.
5. From the repository's root, in a terminal where `gh` is signed in to the account that administers the repository, run `scripts/setup-release-environment.sh shane-kercheval/switchboard`. Milestone 3 describes the script, which an agent prepares. It shows everything it will create and asks before it changes anything. It then asks for each value in the table below by its name, creates the `release` environment limited to the branch `main` with no required reviewer and with administrator bypass turned off, stores the six secrets and two variables in that environment, turns on release immutability and Dependabot alerts, and lists the names GitHub then holds. If it ends by printing a browser step, do that step.
6. Add a passkey to the GitHub account that owns the repository, and sign in with it.

When GitHub reports a Dependabot alert, the maintainer gives its link to an agent, which upgrades the dependency in a pull request.

After setup, an agent reads back the environment's branch rule, reviewers, and `can_admins_bypass` field, the names of its secrets and variables, and the immutability and Dependabot settings with read-only `gh api` calls, and reports any difference from the steps above.

To release, the maintainer opens the repository's Actions tab, chooses the release workflow, and clicks "Run workflow". In the form, they keep `main` as the branch, type a version number greater than the newest one on the repository's Releases page, such as `0.2.0` without a leading `v`, and click the form's "Run workflow" button. The run builds, signs, notarizes, checks, and publishes the release. With "Keep as draft" checked, it stops at a draft, which the maintainer tests and then publishes from the draft's edit form. When a run fails before it publishes, the maintainer starts the workflow again with the same version, and `RELEASING.md` covers the rest.

| Name | Kind | Value |
| --- | --- | --- |
| `APPLE_CERTIFICATE` | Secret | The `.p12` file, base64-encoded. |
| `APPLE_CERTIFICATE_PASSWORD` | Secret | The password of the `.p12` file. |
| `APPLE_SIGNING_IDENTITY` | Variable | The certificate's name, in the form `Developer ID Application: <name> (<team id>)`. |
| `APPLE_ID` | Secret | The Apple ID's email address. |
| `APPLE_PASSWORD` | Secret | The app-specific password. |
| `APPLE_TEAM_ID` | Variable | The developer team id. |
| `TAURI_SIGNING_PRIVATE_KEY` | Secret | The contents of the update key's private key file. |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Secret | The password of the update key. |

## Facts this plan relies on

Checked in this repository on 2026-12-07:

- The installed app is signed ad hoc. `codesign -d -r- /Applications/Switchboard.app` prints a designated requirement of the form `cdhash H"..."`. A cdhash is a hash of the build, so every `make deploy` produces an app that macOS treats as new, and Keychain asks for the login password again. `desktop/src-tauri/src/secret_store.rs` documents the same cause.
- Release-profile builds keep Switchboard's own secrets, which are prompt-provider credentials and the agent-access token, in one Keychain item (service `switchboard`, account `mcp-secrets:aggregate`), read through the `keyring` crate in `secret_store.rs`. No other code reads a Keychain secret. The harness sign-in checks in `commands.rs` run `security find-generic-password` without `-w`, so they read no password.
- The prompt service's `render` sends the provider a request each time. Its `list` reads a cache that a sync at launch fills, and that sync leaves out a provider whose request fails.
- Today's build has the hardened runtime on and no entitlements. `desktop/src-tauri/` has no `Info.plist` and no entitlements file, and `tauri.conf.json` is its only Tauri config file.
- "Resume in terminal" sends Apple events by running `/usr/bin/osascript` (`terminal_resume_argv` in `commands.rs`).
- Quitting goes through `QuitCoordinator` (`lifecycle.rs`), `start_quit_confirmation`, and `finish_orderly_quit` (`lib.rs`). `finish_orderly_quit` shuts down agent access, cancels forwards and workflow runs, drains every agent's turns, releases the projects' instance locks, saves the window geometry, calls `approve_exit`, and exits. `QuitCoordinator::cancel` resets the `Checking` and `Confirming` phases and no other.
- Every turn passes through `ProjectDispatchContextFactory::preflight` (`dispatch_context.rs`) before it is journaled and before a harness process starts. This holds for a send from the window, a send through agent access, a workflow step, and a message taken from an agent's queue. A refusal there fails that one message, and the user reads the refusal's text on the failed send. Four places build the factory's `DispatchDeps` in production code, three in `commands.rs` and one in `workflow_commands.rs`, and a test helper in `commands.rs` builds a fifth.
- An agent's actor takes the next message off its queue and then calls `preflight` (`crates/dispatcher/src/lib.rs`). A queued message is not journaled until its turn starts, so a message refused at that point is gone unless its sender sends it again.
- `Dispatcher::has_pending_work` is true for an agent with a running turn, a queued message, or an actor that is closing. An actor answers no command while it starts a turn, so a call made then returns true once the turn is running.
- `app_has_active_work` asks about the agents listed in `agents_by_id`. `begin_maintenance` in `commands.rs` removes a project's agents from that map before it stops them, so the check misses their turns while it runs. Changing a project's folder and deleting a project call it.
- Every workflow run registers in `register_live_run` (`workflow_commands.rs`), which checks and inserts under one lock of `workflow_runs`. Forwards register with one locked insert into `forwards`, in `forward_message_inputs` and `forward_prompt_inputs` (`commands.rs`). The window's forward commands and agent access both call those two functions. A forward leaves `forwards` when the function returns the composed message, which is before the caller sends that message to an agent.
- `Dispatcher::shutdown_agent` drops an agent's slot once its actor has stopped, so a send that arrives afterwards creates a new actor.
- `SettingsButton` renders in two places: the title bar in `App.svelte`, shown while Settings is closed and the projects sidebar is collapsed, and the sidebar header in `ProjectsSidebar.svelte`. Neither renders while the project list is empty.
- The window already computes which projects are not idle, in `projectIsIdle` and the activity observer in `desktop/src/lib/state/workspace.svelte.ts`. That is the window's own observation: a project whose roster the window never loaded reads as idle.
- Four path dependencies on workspace crates carry `version = "0.0.1"`: three in `desktop/src-tauri/Cargo.toml` and one in `crates/workflow/Cargo.toml`.
- The compiled executable is named `switchboard-app`.
- No package in the pnpm workspace defines an install script, and the workspace allows no dependency's install script to run.
- `make debug-app` installs a debug build into `~/Applications` and opens it.
- The single-instance plugin is registered only in release-profile builds.
- `hygiene.yml` runs on a push to `main` and on a pull request, and skips a change that touches only `docs/`.
- The repository pins the `tauri` crate at 2.11.1, `tauri-build` at 2.6.1, `@tauri-apps/api` at 2.11.0, `@tauri-apps/cli` at 2.11.1, and Rust at 1.95.0.
- The Tauri CLI's help shows that `--config` may be given several times and merges in order, that `tauri build --no-bundle` compiles without bundling, that `tauri bundle` bundles an app that is already built and takes `--target`, `--bundles`, and `--config`, and that `tauri signer` has `sign` and `generate` and no verify command.

Read in published source and documentation on 2026-12-07:

- **Versions.** `tauri-plugin-updater` 2.14.1 is the newest release and requires `tauri ^2.12`. The newest `tauri` crate is 2.13.0, the newest `tauri-build` is 2.8.0, and the newest `@tauri-apps/api` and `@tauri-apps/cli` are 2.13.0. The CLI fails `tauri build` when the `tauri` crate and `@tauri-apps/api` differ in minor version.
- **Commands.** Tauri runs an async command's future on its own runtime until it finishes, whether or not the window that invoked it still exists.
- **Restart.** In Tauri 2.11.1 and 2.13.0, `AppHandle::request_restart` fires `RunEvent::ExitRequested` with the code `RESTART_EXIT_CODE` and then `RunEvent::Exit`, and `prevent_exit` is ignored for that code. Plugins handle `Exit` before the new process starts, and the single-instance plugin removes its socket there. On macOS that plugin names its socket in `/tmp` from the bundle identifier alone, so every macOS user account on one Mac uses the same socket path.
- **Updater configuration.** `bundle.createUpdaterArtifacts: true` makes the bundler write `<name>.app.tar.gz` and `<name>.app.tar.gz.sig` beside the `.app`. `plugins.updater.pubkey` holds the public key's content and is required, and `plugins.updater.endpoints` lists manifest URLs. With `plugins.updater.requireSignedVersion: true`, the plugin rejects an archive whose signature does not record the version in the manifest. CLI 2.13 records the version in the signature, and CLI 2.11 does not. The bundler reads the private key from `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. When the private key does not match the public key in the config, the CLI prints a warning and still writes the `.sig` file. The CLI writes the signature's trusted comment as `timestamp:<seconds>`, `file:<name>`, and `version:<version>`, separated by tabs. `tauri signer sign --app-version <version>` signs a file by hand with a chosen version.
- **Manifest.** The manifest needs `version` and `platforms`. Each platform entry needs `url` and `signature`, where `signature` is the content of the `.sig` file. The plugin validates the whole file before it compares versions, and it offers an update only when the manifest's version is greater than the running one. An Apple silicon app looks up the platform key `darwin-aarch64-app` and then `darwin-aarch64`.
- **Download and install.** `Update::download` returns the archive's bytes after verifying the signature. `Update::install` verifies them again, extracts them to a temporary directory, and swaps the result with the `.app` bundle that the running executable belongs to. If the swap is denied for lack of permission, the plugin asks for an administrator password through a system dialog. If the swap fails and the plugin cannot put the old app back, it returns `PreviousAppNotRestored`. `Update::install` blocks its thread until it returns, including while that dialog is open. By default the plugin puts no timeout on the request for the manifest or on the download.
- **Bundler.** The bundler notarizes and staples the `.app`. It signs the DMG unless the signing identity is `-`, and it does not notarize the DMG. For an Apple silicon build the DMG is named `Switchboard_<version>_aarch64.dmg`. The bundler writes the workspace version into `CFBundleShortVersionString`, merges a file named `Info.plist` in the `src-tauri` folder into the generated one, and applies the file named by `bundle.macOS.entitlements` when it signs. The CLI does not pass `--locked` to Cargo. `tauri bundle` runs `beforeBundleCommand` when the config sets one. It runs `cargo metadata`, and with `rust-toolchain.toml` in the checkout, rustup downloads the pinned toolchain when it is not installed. It runs no Cargo build and no `beforeBuildCommand`.
- **Tauri configuration.** When `version` is absent from `tauri.conf.json`, Tauri uses the version from `Cargo.toml`. Tauri merges a platform-specific file beside it into the config whenever one exists. On macOS that file is named `tauri.macos.conf.json`, `tauri.macos.conf.json5`, or `Tauri.macos.toml`. Tauri reads the key `before-bundle-command` as `beforeBundleCommand`. Signing imports a certificate from `APPLE_CERTIFICATE` and `APPLE_CERTIFICATE_PASSWORD`, and notarization reads `APPLE_ID`, `APPLE_PASSWORD`, and `APPLE_TEAM_ID`.
- **GitHub.** The `releases/latest` URLs skip drafts and pre-releases. Each job of a workflow runs on its own fresh machine, and a job that does not name an environment does not receive that environment's secrets. Steps of one job share a machine on which every step can become root, so a secret given to one step is not safe from another step of the same job. `actions/checkout` stores the job's token in `.git/config` unless `persist-credentials: false` is set. Artifact upload does not keep a file's mode. `gh` reads its token from `GH_TOKEN` in a workflow step and fails without it. With release immutability on, the files of a published release cannot be added, replaced, or deleted. The release itself can be deleted, and its tag name can then never be used again. A draft becomes immutable when it is published.
- **Apple.** `CFBundleShortVersionString` is three integers separated by periods. The file-based Keychain records which apps may read an item by their designated requirement.

Read in this repository's settings and in GitHub's documentation on 2026-12-08:

- **This repository.** `gh api` shows one ruleset, `protect-main`. It applies to the default branch, requires a pull request with one approving review and linear history, blocks deletion and force pushes, and lets only the admin role bypass it. No ruleset covers tags. One account has the admin role and one has the write role. The repository has no repository-level secrets or variables, and a workflow's token has read permission unless the workflow asks for more.
- **Starting a workflow by hand.** GitHub shows the "Run workflow" button only for a workflow with a `workflow_dispatch` trigger whose file is on the default branch. Running it needs write access, and the form chooses the branch to run on. Source: [Manually running a workflow](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow).
- **Inputs.** A `workflow_dispatch` input can be a `string` or a `boolean`, and the `inputs` context keeps a boolean as a boolean. Source: [Workflow syntax](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax).
- **The workflow's token.** An event caused by `GITHUB_TOKEN` starts no workflow run, except `workflow_dispatch` and `repository_dispatch`, so the release and the tag that a release run creates start no workflow. Source: [GITHUB_TOKEN](https://docs.github.com/en/actions/concepts/security/github_token).
- **Environments.** GitHub matches a deployment branch rule against the run's `GITHUB_REF`, which for `workflow_dispatch` is the branch chosen in the form. An environment's secrets are available only to jobs that reference the environment. Source: [Deployments and environments](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments).
- **Concurrency.** With `cancel-in-progress: false`, a run that joins a group in which a run is in progress waits as pending. A newer run cancels a pending one and takes its place. Source: [Control the concurrency of workflows and jobs](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency).
- **Releases API.** A newly published release becomes the latest release by default. A release's `target_commitish` "determines where the Git tag is created from" and is "Unused if the Git tag already exists". "List releases" returns at most 100 releases per page, and "Only users with push access will receive listings for draft releases." The documentation does not say which earlier tag generated release notes start from when `previous_tag_name` is not given. Source: [REST API endpoints for releases](https://docs.github.com/en/rest/releases/releases).
- **`gh release create`.** With files attached, it creates a draft, uploads each file, and then publishes the release, in separate requests. Without `--draft`, it first refuses when a published release has the tag, and it deletes its own draft when an upload or the publish fails. With `--draft`, it leaves a partly uploaded draft in place. `--notes-start-tag` sets `previous_tag_name`. Source: [gh release create](https://cli.github.com/manual/gh_release_create), and `pkg/cmd/release/create/create.go` and `http.go` in [cli/cli](https://github.com/cli/cli).
- **Draft lookups in `gh`.** `gh` finds a draft by what its source calls the draft's "pending tag name", through GraphQL, because the REST endpoint for a release by tag finds only published releases. It returns the first such draft. `gh release list` returns 30 releases unless given `--limit`. Source: `pkg/cmd/release/shared/fetch.go` and `pkg/cmd/release/list/list.go` in [cli/cli](https://github.com/cli/cli).
- **Notarization log.** When Apple does not accept the app, Tauri runs `xcrun notarytool log` for the submission and puts Apple's log in its error. Source: `crates/tauri-macos-sign/src/lib.rs` at the tag `tauri-v2.13.0` in [tauri-apps/tauri](https://github.com/tauri-apps/tauri).
- **Immutable releases.** Publishing locks only the files and the tag. The title, the notes, and the pre-release and latest flags stay editable. A draft has no protection until it is published. GitHub recommends creating a draft, attaching every file, and then publishing it. Source: [Immutable releases](https://docs.github.com/en/code-security/supply-chain-security/understanding-your-software-supply-chain/immutable-releases).
- **Runner image.** The `macos-15` arm64 image, version 20261130.0572.1, lists no `minisign`, and its OpenSSL is 1.1.1w. Source: [macOS 15 arm64 image readme](https://github.com/actions/runner-images/blob/main/images/macos/macos-15-arm64-Readme.md).

Tested on 2026-12-08 in throwaway directories:

- pnpm 11.1.1 runs a `.pnpmfile.cjs` at the workspace root on `pnpm --dir <package> exec` and on `pnpm install --ignore-scripts`, and does not run it on `pnpm install --ignore-scripts --ignore-pnpmfile`.
- rustup 1.29.0 runs the `cargo` of a toolchain that `rust-toolchain.toml` names by absolute `path`, for `cargo metadata --no-deps` as for any other Cargo command. It refuses a relative `path`.
- rustup 1.29.0 takes the toolchain from the nearest `rust-toolchain` or `rust-toolchain.toml` file, starting in the directory the command runs in and going up. In a directory that holds both files, it uses `rust-toolchain`. The rustup book's [Overrides](https://rust-lang.github.io/rustup/overrides.html) page gives the full order: a `+<toolchain>` argument, `RUSTUP_TOOLCHAIN`, then the nearest directory override (`rustup override set`) or toolchain file, then the default toolchain.
- GNU Make 3.81, the version macOS ships, reads `GNUmakefile` in preference to `Makefile` when a directory holds both. The GNU Make manual's [Makefile Names](https://www.gnu.org/software/make/manual/html_node/Makefile-Names.html) page says that make tries `GNUmakefile`, `makefile`, and `Makefile`, in that order.
- A second checkout held only the packages in the pnpm lockfile, installed with `--ignore-scripts --ignore-pnpmfile`, and an executable that `make release-compile` built in a first checkout. In it, `make release-bundle`, signing ad hoc and with a throwaway update key, wrote the app, the DMG, the update archive, and its signature. The second checkout had no `desktop/dist` before or after, and its app was byte-identical to one bundled in the first checkout.
- `make set-version VERSION=0.0.2`, run on a copy of the repository with an empty Cargo home, downloaded the crates.io index and no crate. It changed one line of `Cargo.toml` and nine `version` lines of `Cargo.lock`.
- Node 22.22.1's `crypto` module offers the `blake2b512` hash, and it signs and verifies with Ed25519, including with a public key imported from its raw 32 bytes.

Read in this repository, in published source, and in GitHub's documentation on 2026-12-09:

- **A release binary outside its bundle.** The Tauri CLI adds the `tauri/custom-protocol` feature to every `tauri build`, with or without `--no-bundle`, so the compiled binary serves the frontend from its own embedded copy and needs no development server (`build_options` in `crates/tauri-cli/src/interface/rust.rs` at the tag `tauri-cli-v2.13.0`). Tauri embeds an `Info.plist` in the binary only for a development build (`crates/tauri-codegen/src/context.rs`). In this repository, `notification.rs` checks for a bundle before it uses `UNUserNotificationCenter` and logs once when there is none, and no code reads the bundle's resources. The release profile in the root `Cargo.toml` sets `panic = "abort"`, so a panic on any thread ends a release build's process. `abort_startup` in `lib.rs` writes its message to standard error and then waits on a dialog until someone dismisses it, so a release build that cannot start keeps running. The processes the app starts on its own, such as `git`, `security`, and `agy` probes, exit by themselves, and WebKit's helper processes are services that `launchd` starts, not children of the app.
- **Config directory of a release build.** A release build ignores `SWITCHBOARD_CONFIG_DIR` and always uses the `switchboard` directory that the `directories` crate resolves (`config_dir` in `lib.rs`). The session locks resolve the same way in every build. `dirs-sys` 0.5.0, which `directories` uses, takes the home directory from `HOME` first.
- **Environments API.** `PUT /repos/{owner}/{repo}/environments/{name}` creates or updates an environment and takes `wait_timer`, `prevent_self_review`, `reviewers`, and `deployment_branch_policy`. That policy needs both `protected_branches` and `custom_branch_policies`, one true and the other false. With `custom_branch_policies: true`, only branches added with `POST /repos/{owner}/{repo}/environments/{name}/deployment-branch-policies` and `type: branch` can use the environment. The documentation has no field for "Allow administrators to bypass configured protection rules". The API has one anyway: `gh api repos/cli/cli/environments` returned `can_admins_bypass` for each of its six environments, three `true` and three `false`, and the go-github client sends `can_admins_bypass` in the create-or-update request, with the comment "As the default value for CanAdminsBypass is true, a nil value here marshals to true" (`github/repos_environments.go` in [google/go-github](https://github.com/google/go-github)). Sources: [REST API endpoints for deployment environments](https://docs.github.com/en/rest/deployments/environments) and [REST API endpoints for deployment branch policies](https://docs.github.com/en/rest/deployments/branch-policies).
- **Repository settings API.** `PUT /repos/{owner}/{repo}/immutable-releases` turns on immutable releases and can answer 409 Conflict, and `GET` on the same path is documented to answer 200 with `enabled` when they are on and 404 when they are off. For this repository, with immutable releases off, it answered 200 with `enabled: false`. `PUT /repos/{owner}/{repo}/vulnerability-alerts` turns on Dependabot alerts and the dependency graph. Both `PUT` requests need admin access. Source: [REST API endpoints for repositories](https://docs.github.com/en/rest/repos/repos).
- **`gh secret set` and `gh variable set`.** With `--env`, each sets an environment's secret or variable. Without `--body`, each reads the value from standard input and removes trailing carriage returns and line feeds from it. Source: their `--help` in `gh` 2.103.3, and `pkg/cmd/secret/set/set.go` and `pkg/cmd/variable/set/set.go` in [cli/cli](https://github.com/cli/cli).
- **Restart on macOS.** Tauri 2.13.0 relaunches an app that runs inside a bundle with `/usr/bin/open -n -g <bundle> --args ...`, and `-g` starts the app without bringing it to the front (`restart_macos_app` in `crates/tauri/src/process.rs`). tao 0.38.0 calls `activateIgnoringOtherApps(true)` when the app finishes launching, unless the builder turns that off, and its `set_focus`, which `show_main_window` calls, calls `makeKeyAndOrderFront` and then the same method (`app_state.rs` and `window_delegate.rs` in `src/platform_impl/macos`).
- **The updater plugin's features.** `tauri-plugin-updater` 2.14.1 enables `rustls-tls`, `system-proxy`, and `zip` by default. On macOS it depends on `tar` and `flate2` whatever its features, and its macOS install extracts the update archive with them.

Confirmed on 2026-12-09 by the maintainer's run of `scripts/setup-release-environment.sh` against this repository, and by reading the settings back with read-only `gh api` calls afterwards:

- GitHub accepts an environment request with an empty `reviewers` list. The `release` environment has no reviewers.
- An environment created with `deployment_branch_policy` set to `protected_branches: false` and `custom_branch_policies: true`, and limited with `POST /repos/{owner}/{repo}/environments/{name}/deployment-branch-policies` with `name: main` and `type: branch`, has one protection rule, of type `branch_policy`, and its branch policy list holds one policy, with `name: main` and `type: branch`.
- GitHub accepts `can_admins_bypass: false` in the create-or-update request on the first request, without a 422, and returns `can_admins_bypass: false` when the environment is read.

Confirmed on 2026-12-09 by two runs of the release workflow on `main` for the version `0.0.2` with "Keep as draft" checked (runs 48393861295 at `0c64a7c` and 48403153334 at `0a315df`), and by reading the results with read-only `gh`, `git ls-remote`, and `curl` calls:

- The `build` job passes with no secret. It finds the passing `hygiene` run of the push to `main` for the commit, and a release binary started outside its bundle on a hosted `macos-15` runner is still running 30 seconds later.
- `make release-bundle` signs with the Developer ID and notarizes on a GitHub runner, on a binary that the other job compiled. `scripts/verify-release.sh --notarized` and `scripts/verify-update-signature.sh` pass on the result.
- A draft release creates no tag. The draft holds `Switchboard.dmg`, `Switchboard.app.tar.gz`, `Switchboard.app.tar.gz.sig`, and `latest.json`, and its `target_commitish` is the run's commit. While only a draft exists, an unauthenticated request to the releases API lists no release, and `releases/latest/download/Switchboard.dmg` returns 404.
- The `release` job's token, with `contents: write`, lists and deletes draft releases. The second run deleted the first run's draft and left exactly one draft for `0.0.2`.
- The first run's log holds no email address, and secret values appear as `***`.
- GitHub sometimes cancels a queued `macos-15` job after 15 minutes with "The job was not acquired by Runner of type hosted even after multiple attempts". `gh run rerun <id> --failed` restarts it.

Confirmed on 2026-12-09 by the environment probe of milestone 3, pushed by the repository's administrator: a job that names the `release` environment, in a run on another branch, fails with "Branch "environment-probe" is not allowed to deploy to release due to environment protection rules." The job gets no runner and runs no step. This holds with `can_admins_bypass` false, as the setup script leaves it, and the probe does not show what a run on another branch receives when bypass is on.

Checked on 2026-12-09 on the maintainer's Mac, running macOS 27.0.1, with the DMG of the second run downloaded through the releases API and given a `com.apple.quarantine` attribute, as a browser download has, and without opening the app:

- The DMG passes `codesign --verify --strict` and `xcrun stapler validate`, and `spctl --assess --type open --context context:primary-signature` accepts it with `source=Notarized Developer ID`. It holds `Switchboard.app` and a link to `Applications`.
- The app inside it is version `0.0.2`, identifier `com.switchboard.desktop`, `arm64`, with the hardened runtime. It passes `codesign --verify --deep --strict` and `xcrun stapler validate`, `spctl --assess --type execute` accepts it with `source=Notarized Developer ID`, and `syspolicy_check distribution` reports that it passed all pre-distribution checks. The app in the mounted image had no quarantine attribute, so its verdict was read without one.

Confirmed on 2026-12-09 in the debug app with the fake update:

- With `SWITCHBOARD_FAKE_UPDATE=failed`, the Update button shows left of the settings icon about 15 seconds after launch. A click leaves the button enabled, and the Settings row shows the failure sentence and the fake's message. Quit then ends the process.
- With `SWITCHBOARD_FAKE_UPDATE=ready`, in an app opened with `open --env` and in front, a click on Update ends the process within about a second and a new process starts. The new process still has the variable set, and its window shows the Update button again. Without the restart marker, Claude was in front after the restart, and the new window's buttons were gray. A switch to Claude during the run would leave the same result, so the run does not show whether the relaunched window opens behind.
- With the restart marker calling `show_main_window` at startup, and the debug app in front before the click, the click on Update ended the old process, a new one started, and `update-restart` was gone.
- Claude was in front after that restart, and the maintainer may have switched to Claude during the run, so the run does not show whether the window was brought forward.
- With Finder brought to the front by `open -a Finder`, `open "<debug app>"`, run from a process whose app was not in front, brought the running debug app to the front within 4 seconds.
- With the restart marker opening the app's own bundle at startup, and the Mac left untouched during the run, the debug app was in front before the click. The click on Update ended the old process within about a second, and a new process started. Three seconds and ten seconds after the old process exited, `lsappinfo info -only name "$(lsappinfo front)"` named "Switchboard (debug)" with a new application serial number (`0x666d667`, where it was `0x6668662` before the click), so the relaunched copy was in front. `update-restart` did not exist afterwards.

Confirmed on 2026-12-09 in milestone 5, by release runs 48454922493 for `0.0.9` and 48459151087 for `0.1.0`, both building `6993e49` with "Keep as draft" checked, and on the maintainer's Mac, running macOS 27.0.1:

- Both runs passed on the first attempt. The `0.1.0` run deleted the `0.0.9` draft and created the `0.1.0` draft with the four files, and the draft's target was the commit the `0.0.9` run built.
- The `0.0.9` DMG was downloaded with Chrome, so the installed app had a quarantine attribute. At the first open, macOS showed one dialog, `"Switchboard" is an app downloaded from the Internet. Are you sure you want to open it?`, which said that Apple checked the app for malicious software and found none. No malware warning appeared.
- `0.0.9`'s first launch raised no Keychain prompt, and `0.0.9` rewrote the Keychain item that holds the prompt providers' credentials, which was created on 2026-08-26. A Developer ID build from a worktree had run on that Mac earlier the same day, which probably explains the missing prompt. That was not verified. Only the item's metadata was read.
- While `0.1.0` was a draft, `releases/latest/download/latest.json` returned 404, so the installed `0.0.9` found no update.
- The `0.1.0` DMG, downloaded through the releases API and given a quarantine attribute, and the app inside it pass `spctl` as "Notarized Developer ID", `xcrun stapler validate`, and `syspolicy_check distribution`. The app is version `0.1.0`, `arm64`, and its designated requirement is identical to the installed `0.0.9`'s.
- Publishing the kept `0.1.0` draft through the REST API, with `gh api -X PATCH` setting `draft` to false and `make_latest` to true, created the tag `v0.1.0` at the draft's target, `6993e49`, and GitHub marked the release immutable. `main` had not moved since the run, so this does not show which commit the tag gets when `main` has moved. The browser's edit form was not used.
- Within a minute of publishing, `releases/latest` was `v0.1.0`, and `releases/latest/download/latest.json` served version `0.1.0`.
- Later the same evening, `scripts/check-latest-release.sh 0.1.0 shane-kercheval/switchboard` passed: it printed that `releases/latest/download/latest.json` names version `0.1.0` and that its archive downloads.
- In `0.0.9`, a click on "Check for updates" found `0.1.0`, and a click on Update installed it and restarted the app. `/Applications/Switchboard.app` was then version `0.1.0`, accepted by `spctl` as "Notarized Developer ID", with a designated requirement identical to `0.0.9`'s. `pgrep -u "$USER" -x switchboard-app` printed exactly one process, so in a release build, where the single-instance plugin is registered, the relaunched process started. `update-restart` was gone, and the maintainer reported that the window came back in front.
- After the update, agent access listed all 12 projects, and an agent that had answered a message before the update answered a new one in the same session, with a detail from its previous turn.
- On `0.1.0`, as the maintainer reported, a prompt from Tiddly's prompt server, signed in with OAuth, rendered when sent to an agent, a notification arrived, and "Resume in terminal" worked. After the update, the maintainer saw no permission prompt for Keychain, notifications, or Terminal.

Not verified:

- A Keychain item that only ad hoc builds have used raises a prompt once at the first launch of a Developer ID build. On the maintainer's Mac no prompt appeared, and a Developer ID build had run there earlier the same day.
- Publishing a kept draft, through its edit form in the browser or through the REST API, creates the tag at the commit the draft names when `main` has moved since the run, and does not reset the target to `main`. Nothing documents either behavior. When `0.1.0` was published, `main` had not moved.
- The Apple Events entitlement is what keeps "Resume in terminal" working in a signed build. The check proves only that it works with the entitlement present.
- How the app behaves on macOS versions older than the ones a release was tested on. The plan sets no minimum version, and the README lists the tested versions.

## Milestone 1. Upgrade Tauri to 2.13

### Goal

The app builds and runs on Tauri 2.13, which the current updater plugin requires.

### Implementation

Move these together, with `cargo update -p` and `pnpm update` as the working rules describe, and commit the manifests and both lockfiles in one commit:

- The `tauri` crate to 2.13.0 and `tauri-build` to 2.8.0. Let Cargo move the four Tauri plugins the app already uses to the versions that resolve with them.
- `@tauri-apps/api` and `@tauri-apps/cli` to 2.13.0, and the two JavaScript plugin packages to the versions that match their crates.

Change no application code unless the upgrade requires it. If it requires more than mechanical changes, stop and report what it requires.

### Definition of done

- `make check` passes.
- `make deploy` builds and installs the app. This is the first command that runs `tauri build`, which is where a version mismatch between the crate and the JavaScript packages fails.
- In the installed app: a project opens, an agent answers a message, a notification arrives, "Resume in terminal" opens a terminal, closing the window hides it, and Quit with a turn running shows the confirmation.

## Milestone 2. Signed release build from one command

### Goal

On a Mac that has the Developer ID certificate, `make release-build` produces a signed Apple silicon app, a notarized DMG, and the update archive with its signature. All of them carry one version number that is written in one file.

### Implementation

**One version source.** Delete the `version` key from `desktop/src-tauri/tauri.conf.json`. Tauri then uses the crate's version, which `switchboard-app` inherits from `[workspace.package] version` in the root `Cargo.toml`. That line becomes the only place the app's version is written. The `version` fields in the two `package.json` files belong to private packages and nothing reads them, so leave them alone.

Delete the `version = "0.0.1"` key from the four path dependencies on workspace crates. With the key in place, Cargo cannot resolve those dependencies once the workspace version changes.

Add `make set-version VERSION=x.y.z`. It rewrites the version line inside the `[workspace.package]` table only, then runs `cargo update --workspace` so that `Cargo.lock` matches, because CI builds with `--locked`. It fails unless `VERSION` is three integers separated by periods. A suffix such as `-rc.1` is refused, because the version becomes `CFBundleShortVersionString`.

**Signing identity.** Add a Make variable named `SIGNING_IDENTITY`. When it holds more than whitespace, `build` and `release-bundle` set `APPLE_SIGNING_IDENTITY` from it on the Tauri command, because the bundler takes the identity from that environment variable in place of `bundle.macOS.signingIdentity`. Otherwise `build` removes `APPLE_SIGNING_IDENTITY` and signs ad hoc as it does today, and `release-bundle` stops with a message that names the variable. `debug-app` always removes `APPLE_SIGNING_IDENTITY` and signs ad hoc, because a debug build keeps its secrets in a file and not in Keychain. `build` and `debug-app` always remove `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, and the notarization variables, because the bundler notarizes every app it signs while those are set, an ad hoc one included, and a source build is never notarized. `release-compile` signs nothing and never reads the variable. The identity stays out of committed files, so a fork signs with its own certificate.

A source build signed this way has the same designated requirement as a release. A maintainer who runs `make deploy SIGNING_IDENTITY="Developer ID Application: ..."` therefore keeps their Keychain approval from one local build to the next.

**Entitlements and usage string.** Create `desktop/src-tauri/Entitlements.plist` with `com.apple.security.automation.apple-events` set to true, and point `bundle.macOS.entitlements` at it in `tauri.conf.json`. Create `desktop/src-tauri/Info.plist` with an `NSAppleEventsUsageDescription` string that says Switchboard opens a terminal window to resume an agent's session. Both apply to every build, signed ad hoc or with a Developer ID.

**Bundle metadata.** Set `bundle.category` to `public.app-category.developer-tools`, and set `bundle.copyright` and `bundle.publisher`. The About panel and Finder's Get Info show the copyright, and nothing on macOS shows the publisher.

**Release config overlay.** Create `desktop/src-tauri/tauri.release.conf.json`. Only the release targets pass it, so it is the one place that turns a build into a release build:

```json
{
  "bundle": { "createUpdaterArtifacts": true },
  "plugins": {
    "updater": {
      "pubkey": "<content of the update key's public half>",
      "requireSignedVersion": true,
      "endpoints": [
        "https://github.com/shane-kercheval/switchboard/releases/latest/download/latest.json"
      ]
    }
  }
}
```

`pubkey` holds the public half of the update key that the maintainer generated, whose minisign key id is `124A6775703F6641`. `scripts/updater-pubkey.sh` prints the overlay's public key, decoded. It fails unless the value is standard base64 on one line, with its padding and no whitespace, because the updater decodes the value exactly as written, and unless the decoded text is a minisign Ed25519 public key: an `untrusted comment:` line and a key line, each ending in a newline. With `--pub <file>`, it checks a `.pub` file in place of the overlay. `release-compile` runs it before compiling, `release-bundle` runs it before bundling, and `scripts/verify-update-signature.sh` reads the key through it.

**Release targets.** Add three targets. The split into a compile target and a bundle target is what lets milestone 3 run them in separate jobs.

- `release-compile` needs no secret. It runs `tauri build --no-bundle --target aarch64-apple-darwin` with the overlay as `--config`, with `-- --locked` so that Cargo uses the committed lockfile, and with `CARGO_INCREMENTAL=0` like the other build-everything targets. These commands run without any variable that holds or locates a signing or notarization credential: the Node version check and the pnpm install that an outdated install stamp starts, the key check, and the compile. Code that runs during installation or compilation therefore cannot read those variables on a Mac where the maintainer has set them. The `Makefile` keeps those names in one list, `SIGNING_SECRETS`: the six secrets in the table under "Who does what", `APPLE_TEAM_ID`, `APPLE_API_KEY`, `APPLE_API_ISSUER`, `APPLE_API_KEY_PATH`, `TAURI_SIGNING_PRIVATE_KEY_PATH`, and `TAURI_PRIVATE_KEY`, `TAURI_PRIVATE_KEY_PASSWORD`, and `TAURI_PRIVATE_KEY_PATH`, which older Tauri versions read. The commands also run without `MAKEFLAGS` and `MFLAGS`, because they carry every variable given on the `make` command line. `make install` runs its commands the same way when it is run by hand. The overlay is needed here because the updater configuration is compiled into the binary.
- `release-bundle` stops if `SIGNING_IDENTITY` is empty or only whitespace, if `TAURI_SIGNING_PRIVATE_KEY` is empty or unset, or if some but not all of `APPLE_ID`, `APPLE_PASSWORD`, and `APPLE_TEAM_ID` are non-empty, because with only some of them the build would skip notarization and still pass its checks. It then runs the key check, and `scripts/check-bundle-hooks.sh` on `desktop/src-tauri` and the overlay, and stops if either fails, because a bundle hook would run on the machine that holds the keys. It does not depend on the pnpm install stamp, so it never starts an install, and the release job in milestone 3 decides how dependencies are installed. It bundles the binary that `release-compile` built and does not check that the binary comes from the same commit, version, and overlay, so run both on the same commit with the same version. From `desktop/`, it runs the Tauri CLI's entry script, `./node_modules/@tauri-apps/cli/tauri.js`, with Node: `tauri bundle --target aarch64-apple-darwin --bundles app,dmg` with the overlay as `--config`. The `Makefile` names that command `TAURI_CLI` and expands it unquoted, so the path is relative: the shell would split an absolute path where the checkout's path holds a space. The target does not run pnpm, because pnpm runs a `.pnpmfile.cjs` from the repository on `pnpm exec` too. The command's environment differs from the caller's in these variables:
  - `APPLE_SIGNING_IDENTITY` is set from `SIGNING_IDENTITY`.
  - `TAURI_APP_PATH` is set to `desktop/src-tauri`, so that Tauri reads its config from that directory, which the hook check covers, and from no other.
  - `TAURI_CLI_VERBOSITY` is `0`, which overrides `-v`, and `RUST_LOG` is removed, so that the CLI writes no debug log, which prints the certificate's password.
  - `CI` is `true`, with which the bundler skips by default the AppleScript that arranges the DMG window in Finder, so the build needs no permission to control Finder.
  - `APPLE_API_KEY`, `APPLE_API_ISSUER`, and `APPLE_API_KEY_PATH` are removed, because notarization uses the Apple ID only.

  When `APPLE_ID`, `APPLE_PASSWORD`, and `APPLE_TEAM_ID` are all non-empty, Tauri notarizes and staples the app, and the target then submits the DMG with `xcrun notarytool submit --wait` and staples it with `xcrun stapler staple`. Otherwise the target removes all three from the bundle command, and it only signs.
- `release-build` stops before compiling if `SIGNING_IDENTITY` is empty or only whitespace, if `TAURI_SIGNING_PRIVATE_KEY` is empty or unset, if some but not all of the three notarization variables are non-empty, or if `minisign` is missing. It then runs `release-compile`, then `release-bundle`, then `scripts/verify-release.sh`, with `--notarized` when `APPLE_ID`, `APPLE_PASSWORD`, and `APPLE_TEAM_ID` are all non-empty, and then `scripts/verify-update-signature.sh`.

The explicit `--target` puts the outputs under `target/aarch64-apple-darwin/release/bundle/`, in `macos/` and `dmg/`. They do not overwrite `target/release/bundle/macos/`, which `make install-app` copies from.

**`scripts/check-bundle-hooks.sh`.** The script takes the Tauri directory and then each config file that is passed with `--config`, and fails if Tauri could read a bundle hook from any of them. In the directory, `tauri.conf.json` must exist, and a file whose name starts with `tauri` in any letter case fails unless its name is exactly `tauri.conf.json` or `tauri.release.conf.json`, because Tauri merges a platform-specific file such as `tauri.macos.conf.json` without a `--config` flag. The script parses `tauri.conf.json`, the overlay, and each file given after the directory as strict JSON with Node. A file fails if it cannot be read or parsed, or if its `build` object has the key `beforeBundleCommand` or `before-bundle-command`. Parsing catches a key written with a JSON escape, such as `before\u0042undleCommand`, which a text match misses. Add `scripts/check-bundle-hooks.test.sh` and run it from `make test-scripts`. In that test, a directory with a `tauri.conf.json` and an overlay that set no hook passes, and so does a config that holds a hook's name as a value. Each of these fails: either key in `tauri.conf.json`, in the overlay, or in a file given after the directory; a key written with an escape; a platform-specific file in `.json`, `.json5`, or `.toml`, with any letter case and with or without a hook; `TAURI.CONF.JSON`; a directory without `tauri.conf.json`; a config with a comment; a missing file; and a missing directory.

**Script tests.** Add these tests and run them from `make test-scripts`:

- `scripts/set-version.test.sh` runs `make set-version` on a one-crate workspace in a temporary directory, with Cargo offline. A valid version changes only the version line of `[workspace.package]` and the lockfile, and each invalid version changes nothing. When `cargo update` fails, `Cargo.toml` and `Cargo.lock` are put back byte for byte and the backup is removed. The target stops and changes nothing when `Cargo.lock` is missing or the backup cannot be made, and a failed backup leaves no backup directory. The target reports a restore that fails.
- `scripts/updater-pubkey.test.sh` runs the key check on made-up keys: the stand-in, values that are not base64 in the form the updater decodes, and decoded texts with the wrong number of lines, the wrong line endings, or another algorithm.
- `scripts/verify-update-signature.test.sh` runs `scripts/verify-update-signature.sh` with a fake `minisign` that records the key and signature it receives and prints a chosen trusted comment. A `.sig` file that is not base64 on one line fails before `minisign` runs, only the first `version:` field of the trusted comment counts, and `--pubkey` replaces the overlay's key. When `minisign` is not installed, or cannot generate an Ed25519 key pair with `-G -E`, the test prints a line saying so and runs only the fake cases. Otherwise it checks that `scripts/updater-pubkey.sh` accepts both generated public keys, and fails if it rejects one. It then signs a file with a throwaway pair and checks that the real `minisign` passes that signature, and fails it for another key and for a changed file. The wrong versions in the test are computed from the workspace version.
- `scripts/verify-release.test.sh` compiles small app bundles, builds a DMG, signs them ad hoc, and runs `scripts/verify-release.sh` on them with the real `codesign`, `lipo`, `tar`, `spctl`, and `stapler`. Each of these fails its own check: an app without the Apple events entitlement, or with it as a string or as false; an app without the hardened runtime; another identifier; an Intel or universal executable; an executable without execute permission; another version; a change after signing; an update archive whose app differs from the bundle's app in its executable, version, identifier, entitlements, or runtime flag; an update archive whose app gained an Intel slice; an update archive whose executable lacks execute permission or is a symbolic link; an update archive whose `Switchboard.app` is a symbolic link; another top-level entry in the archive; a missing or unreadable archive; a missing or unsigned DMG; and, with `--notarized`, the absence of notarization, where the test checks that the archive's stapler check ran on the extracted copy. An ad hoc signature never passes the Developer ID, designated-requirement, and team checks, so the test checks that `codesign` evaluated the Developer ID requirement and found it unsatisfied, and only the maintainer's `make release-build` shows those checks passing.
- `scripts/release-env.test.sh` runs `make release-compile`, `release-bundle`, and `build` with fake `pnpm`, `node`, `plutil`, `codesign`, and `xcrun`, and a fake Tauri CLI given as `TAURI_CLI`, that record their arguments, directory, and environment, and runs the build command that `make -n debug-app` prints. It checks every variable that the targets above remove, set, or keep, the stops of `release-bundle`, and that the bundle command that `make -n release-bundle` prints runs the Tauri CLI's entry script with Node and not pnpm. It also runs `release-bundle` in a copy of the repository whose path holds a space, with a fake entry script, and checks that the script runs in `desktop/` and receives each argument whole.

**`scripts/verify-release.sh`.** The script takes the bundle directory. It fails unless `SIGNING_IDENTITY` has the form `Developer ID Application: <name> (<team id>)`, and reads the expected team id from the parentheses. It runs every check below, prints each result, and exits non-zero if any failed. A file is signed with a Developer ID certificate of the team when `codesign --verify --strict -R` passes with this requirement: `anchor apple generic`, `certificate 1[field.1.2.840.113635.100.6.2.6] exists` (a Developer ID intermediate certificate), `certificate leaf[field.1.2.840.113635.100.6.1.13] exists` (a Developer ID Application certificate), and `certificate leaf[subject.OU]` equal to the team id.

- The app passes `codesign --verify --deep --strict` and is signed with a Developer ID certificate of the team.
- The app's designated requirement (`codesign -d -r-`) is present and is not a `cdhash`, because Keychain stores it to recognize the app across updates.
- `codesign -dv` reports the identifier `com.switchboard.desktop`, the expected team id, and the `runtime` flag.
- The app's entitlements set `com.apple.security.automation.apple-events` to the boolean true.
- The main executable is a regular file with execute permission, and `lipo -archs` on it prints `arm64`.
- `CFBundleShortVersionString` in the app's `Info.plist` equals the workspace version.
- The update archive holds only `Switchboard.app` at its top level, and it is a directory, not a symbolic link. The app inside it, extracted to a temporary directory, passes `codesign --verify --deep --strict`, is signed with a Developer ID certificate of the team, has the same code hash (`CDHash` in `codesign -dvvv`) as the app in the bundle directory, and has an arm64-only main executable that is a regular file with execute permission. The code hash covers the arm64 code of the executable, the `Info.plist`, the resources, the entitlements, the identifier, the team, the flags, and the designated requirement, so the script does not check those fields on the archive's app. The hash does not cover the certificate that signed the app, the stapled ticket, file types and modes, or an added Intel slice.
- The DMG, `dmg/Switchboard_<version>_aarch64.dmg`, passes `codesign --verify --strict` and is signed with a Developer ID certificate of the team.
- With `--notarized`: `spctl -a -vv` on the app reports `source=Notarized Developer ID`, and `xcrun stapler validate` passes on the app, on the archive's app, and on the DMG.

**`scripts/verify-update-signature.sh`.** The script takes the update archive and its `.sig` file, and needs `minisign`. It verifies the signature against the public key in `tauri.release.conf.json`, or against the `.pub` file given with `--pubkey <file>`. Tauri stores both as base64 of minisign's text format, and the updater decodes them exactly as written, so the script fails unless the `.sig` file is standard base64 on one line, then decodes each and runs `minisign -V`. The first tab-separated field of the trusted comment that starts with `version:` must hold the workspace version, because the updater reads that field and rejects a signature that records another version or none.

**`AGENTS.md`.** Add `set-version`, `release-compile`, `release-bundle`, and `release-build` to the list of `make` targets, with one line each, and name the new script tests in the description of `make test-scripts`.

### Definition of done

- `make set-version VERSION=9.9.9` changes the root `Cargo.toml` and `Cargo.lock` and nothing else, and a build afterwards reports 9.9.9 in the About panel. `make set-version VERSION=1.0.0-rc.1` fails. Revert after checking.
- `make build` without `SIGNING_IDENTITY` produces the same ad hoc app as before, and `make check` passes, including `scripts/check-bundle-hooks.test.sh`.
- With `TAURI_SIGNING_PRIVATE_KEY` set to a placeholder, `make -n release-compile` prints a command that removes the variable from its environment.
- The maintainer runs `make release-build` with the identity and the update key set. `scripts/verify-release.sh` passes without `--notarized`, and `scripts/verify-update-signature.sh` passes.
- The maintainer runs it again with the notarization variables set, and `scripts/verify-release.sh --notarized` passes.
- The signature check catches a wrong key: with a second key pair from `tauri signer generate` as the private key, `scripts/verify-update-signature.sh` fails.
- The signature check catches a wrong version: after `pnpm --dir desktop tauri signer sign --app-version 9.9.9`, run on the update archive with the real update key, has replaced the `.sig` file, `scripts/verify-update-signature.sh` fails at the trusted comment.
- In the signed app, launched from Finder, "Resume in terminal" opens Terminal and iTerm2. macOS asks once for permission to control each.

## Milestone 3. Release workflow

### Goal

Running the release workflow on `main` with a version number publishes a GitHub Release that holds the DMG, the update archive, its signature, and the update manifest, after the signature and notarization checks pass, and then confirms that `releases/latest` serves the new manifest and archive. With "Keep as draft" checked, the release stays a draft until the maintainer publishes it.

### Implementation

**Merge order.** Milestones 1 to 3 merge to `main` in one pull request before this milestone's first run, because GitHub shows "Run workflow" only for a workflow whose file is on the default branch. Milestone 4 follows in a second pull request, which must be on `main` before milestone 5's first release run, because the workflow builds every release from `main`. Milestone 5's documentation changes merge in their own pull request after `0.1.0` is published, as its step 6 says. The maintainer decides when to open and merge each pull request.

**`.github/workflows/release.yml`.** The workflow has a `workflow_dispatch` trigger with two inputs: `version`, a required string described as "Version to release, such as 0.2.0, without a leading v", and `keep_as_draft`, a boolean described as "Keep as draft" that defaults to false. It sets `permissions: {}` at the top level, so that each job has only the permissions it names, and `concurrency` with the group `release` and `cancel-in-progress: false`, so that no two runs overlap. Steps read the inputs through `env`, never through `${{ }}` inside a `run` script, because the shell would execute the typed text. Both jobs run on `macos-15`, check out `github.sha` with `persist-credentials: false` and the default depth, and set up pnpm, Node, and Rust the way `hygiene.yml` does, without `rust-cache` and without the pnpm cache. Pin every action to a commit SHA. Never add a `pull_request_target` trigger to this file.

Job `build` names no environment. It has `permissions` with `contents: read` and `actions: read`, and `timeout-minutes: 120`, because it may wait 40 minutes for the tests before it compiles. Its steps:

1. Fail unless `github.ref` is `refs/heads/main`, with a message that says to run the workflow from `main`. The `release` environment's branch rule is what withholds the keys from other branches. This step makes the refusal come first and say why.
2. Check out the run's commit.
3. Run `scripts/check-release-request.sh "$VERSION" "$GITHUB_REPOSITORY"`, described below, with `GH_TOKEN: ${{ github.token }}` on this step and on no other step of this job. It runs before the toolchain setup, so that a refused version fails within a minute.
4. Set up pnpm, Node, and Rust.
5. Run `make set-version VERSION="$VERSION"`.
6. Run `make install`, then `make release-compile`.
7. Run `scripts/check-launch.sh target/aarch64-apple-darwin/release/switchboard-app`, described below. This job holds no keys and its token is read-only, so starting the binary here exposes nothing that compiling did not.
8. Upload the compiled executable, `target/aarch64-apple-darwin/release/switchboard-app`, as a workflow artifact that holds that one file, with a one-day retention.

Job `release` has `needs: build`, `environment: release`, `permissions: contents: write`, and `timeout-minutes: 60`, so that a notarization request that never returns does not hold a runner for GitHub's six-hour default. It runs no compiler and no dependency's install or build script, it installs only the packages in the pnpm lockfile and the Node, pnpm, and Rust versions that the repository pins, and it never executes the file that the `build` job produced. Its steps:

1. Check out the run's commit, and set up pnpm, Node, and Rust.
2. Run `make set-version VERSION="$VERSION"`. Its `cargo update` reads the crates.io index and compiles nothing.
3. Run `pnpm install --frozen-lockfile --ignore-scripts --ignore-pnpmfile` in place of `make install`, so that no install script and no `.pnpmfile.cjs` runs in this job, even if the workspace later allows install scripts.
4. Download the artifact into an empty directory, and run `scripts/stage-release-binary.sh`, described below, to check the file and copy it to where `release-compile` wrote it, under `target/aarch64-apple-darwin/release/`.
5. Run `make release-bundle` with the environment's secrets and variables as `env` on this step only, and with `SIGNING_IDENTITY` set from `APPLE_SIGNING_IDENTITY`.
6. Run `scripts/verify-release.sh --notarized target/aarch64-apple-darwin/release/bundle`, with `SIGNING_IDENTITY` set as in step 5.
7. Run `scripts/verify-update-signature.sh` on the update archive and its `.sig` file.
8. Copy the DMG to `Switchboard.dmg`, so that the README's download link does not change from release to release.
9. Run `scripts/release-manifest.sh` to write `latest.json`.
10. Run `scripts/publish-release.sh`, described below, with the version, the repository slug, `github.sha`, the `keep_as_draft` input, and the four files, with `GH_TOKEN: ${{ github.token }}` on this step only.
11. When `keep_as_draft` is false, run `scripts/check-latest-release.sh "$VERSION" "$GITHUB_REPOSITORY"`, described below.

Steps 6 and 7 come before step 10, so no release exists for a build that failed either check.

**`scripts/check-release-request.sh`.** The script takes the version, the repository slug, and an optional `--no-tests`, and runs in a checkout of the commit to release. It prints the result of each check below, and exits non-zero if any check failed:

- The version is three integers with no leading zeros and no suffix, the form that `make set-version` accepts. A version that starts with `v` fails with a message to type it without the `v`, whose example is the rest of the text when that is a valid version, and `0.2.0` otherwise.
- The version is greater than the version of every published release, compared as three integers. Drafts do not count, and with no published release any version passes. When this check fails, the message gives the newest published version. A version equal to it fails with a message that the version is already published, that the workflow must not be started again for it, and that a failed run for it goes to an agent, because that case arises when a run published the release and then failed its last step. A published release whose tag is not `v` followed by three integers fails the check, because the script cannot compare it.
- No tag `v<version>` exists on `origin`, because GitHub would create the release at an existing tag and ignore the run's commit. The message says to start the workflow again with a greater version. A failed lookup fails the check.
- Unless `--no-tests` is given, the tests passed: the newest run of `hygiene` that a push to `main` started for `HEAD`'s commit concluded `success`. While no such run exists, or the newest one has not finished, the script checks again every 30 seconds, for up to 40 minutes. Each `hygiene` job stops at 30 minutes, so a run that is still unfinished after 40 minutes has waited more than ten minutes for a runner, and waiting longer rarely helps. A failed read of the runs is tried again at the next interval, and three failed reads in a row fail the check, so that one failed request does not end a wait of up to 40 minutes. When the run concluded any other way, or the wait ran out, the check fails and the message gives the run's URL. For a cancelled run, the message also says that a newer push to `main` cancels the previous push's run, and that starting the release again builds the newer commit.

It reads releases with `gh api --paginate` and a `--jq` filter that prints one line per release, so that every page is read and the pages form one list. It reads workflow runs with `gh run list`, and the tag with `git ls-remote`. Two environment variables set the wait's interval and limit, for the test. Add `scripts/check-release-request.test.sh` and run it from `make test-scripts`. It uses local git repositories, with a bare repository as `origin`, and a fake `gh` that prints chosen output. Each check passes once and fails once. The test also covers a version with a leading `v`, `v` followed by text that is not a version, a version equal to the newest published release, a version lower than it, tags that cannot be read from `origin`, a draft with a greater version, which does not count, a newer published release on the second page, a `hygiene` run that failed, one that was cancelled, one that finishes during the wait, no run before the wait runs out, `--no-tests`, two failed reads of the runs followed by a successful one, three failed reads that are not in a row, and `gh` failing. An unfinished run's conclusion in the fake is an empty string, as `gh` reports it.

This script and its test replace `scripts/check-release-tag.sh` and `scripts/check-release-tag.test.sh`. Delete those two files and their lines in the `Makefile` and `AGENTS.md`.

**`scripts/publish-release.sh`.** The script takes the version, the repository slug, the commit to release, `true` or `false` for keeping the release as a draft, and the files to attach. It runs in the `release` job's checkout and passes the slug to `gh` with `--repo`. Before it changes anything, it fails unless each file to attach is a readable file. Then:

1. It runs `scripts/check-release-request.sh` with `--no-tests`, so that a release published while the run was building is compared too.
2. It reads every release with `gh api --paginate`, as one list, and deletes by id each draft whose tag is `v` followed by a version less than or equal to the run's version. Each line of the list ends with the tag, because a draft's tag is not yet a git tag and can hold spaces or `|`. Before it deletes anything, it stops if the list holds a published release whose version is not lower than the run's version, which happens when someone publishes one after step 1. Just before each delete, it reads that release again by id. A release that is no longer a draft was published during the run: when its version is not lower than the run's version, the script stops before any further delete and before the create, and otherwise the release stays and counts as published in step 3. A release that a person publishes between that read and the delete would still be deleted, and the window is one request long. A draft that is gone at the second read or at the delete counts as skipped. A run therefore replaces its own version's draft, and leaves no older draft that could be published after a newer release.
3. It runs `gh release create --target <commit> --title "v<version>" --generate-notes -- "v<version>" <files>`, with the options before `--` so that a file name that starts with `-` is not read as an option, adding `--notes-start-tag` with the tag of the published release with the highest version, compared as three integers, when one exists, so that the notes list the changes since that release, and `--draft` when asked.

Add `scripts/publish-release.test.sh` and run it from `make test-scripts`. It uses a fake `gh` that prints chosen releases, reads requests from its arguments, and records every call. The test checks that the script deletes drafts of the version and of lower versions and no other release, does not delete a draft whose tag holds a space or ends in `|`, or that has no tag, reads releases from a second page, and skips a draft that is gone at the second read or at the delete. A draft of the version that is published between the list and the delete stops the script before any further delete and before the create, and a lower draft published then stays and becomes the start of the notes. A published release at or above the version that is already in the list stops the script before any delete and before the create. A file to attach that is missing or unreadable fails the script before any delete, and a file whose name starts with `-` reaches `gh` after `--`. The script makes its temporary directory under `TMPDIR` and removes it. It checks the arguments of `gh release create`: the target, `--notes-start-tag` with the highest published version when the list holds it after a lower one, no `--notes-start-tag` without a published release, and `--draft` only when asked. A failure of the request check, a delete for another reason, or the create fails the script.

**`scripts/check-latest-release.sh`.** The script takes the version and the repository slug. It downloads `https://github.com/<slug>/releases/latest/download/latest.json` with `curl`, following redirects, and reads it with Node. It passes when the manifest's `version` equals the given version and a download of the URL in `platforms.darwin-aarch64.url` succeeds, which are the two requests an installed app makes. Otherwise it tries again every 10 seconds for up to five minutes, then fails and prints what it last received. Its failure message says that the release is published, that the workflow must not be started again, and to give the run's URL to an agent. Two environment variables set the interval and limit, for the test. Add `scripts/check-latest-release.test.sh` and run it from `make test-scripts`, with a fake `curl` that serves chosen responses. A manifest that names the version, with an archive that downloads, passes, and so does a manifest that names the previous version for the first requests and the new version after them. Each of these fails: another version, a manifest that is not JSON, a manifest without the `darwin-aarch64` entry, and a failed archive download.

**`hygiene.yml`.** Remove `paths-ignore` from the push trigger, and keep it on the `pull_request` trigger, so that every push to `main` has a `hygiene` run for the release check to find. A push of several commits gets one run, for its last commit, and a release builds the newest commit on `main`. Change the comment above the triggers to say so. Keep `cancel-in-progress: true`: a newer push to `main` still cancels the previous commit's run, and `check-release-request.sh` reports that run as cancelled with the advice to start the release again. In the `scripts` job, add an `actions/setup-node` step with `node-version-file: .nvmrc`, so that the script tests run Node scripts on the Node version the release job uses.

**DMG notarization log.** In `release-bundle`, submit the DMG with `xcrun notarytool submit --wait --output-format json`. When `notarytool` exits with an error or the status in its output is not `Accepted`, fail without stapling, and when the output holds a submission id, run `xcrun notarytool log <id>` with the same credentials and print Apple's log. Tauri already prints Apple's log when Apple does not accept the app. Extend `scripts/release-env.test.sh`: its fake `xcrun` reports the status `Invalid` for the DMG, and the test checks that the target prints the log, does not staple, and fails. The target also fails without stapling when `notarytool` exits with an error before any submission exists, which asks for no log, and when it exits with an error after reporting `Accepted`.

**Signature check without `minisign`.** Add `scripts/minisign-verify.mjs`, which uses only Node's built-in `crypto` module, and have `scripts/verify-update-signature.sh` run it with Node in place of `minisign -V`. The script takes the decoded public key, the archive, and the decoded signature, and follows minisign's format:

- The key is an `untrusted comment:` line and the base64 of `Ed`, an 8-byte key id, and a 32-byte Ed25519 key.
- The signature is an `untrusted comment:` line, the base64 of the algorithm, an 8-byte key id, and a 64-byte signature, a `trusted comment: ` line, and the base64 of a 64-byte global signature.
- The algorithm is `Ed`, where the signature covers the archive itself, or `ED`, where it covers the archive's BLAKE2b-512 hash.
- The two key ids are equal, the signature verifies with the key, and the global signature verifies with the key over the 64 signature bytes followed by the trusted comment's text.
- Both files are UTF-8, because the updater decodes the key and the signature as UTF-8 and rejects any other bytes.

Each base64 line must be canonical: encoding its decoded bytes again gives the same text, so whitespace, missing padding, and nonzero padding bits fail. A carriage return anywhere fails. The script prints the trusted comment's text, and it fails on any other input, including an extra line and base64 that decodes to another length. `verify-update-signature.sh` keeps its other checks and its output. Remove the `minisign` check from that script and from `release-build`.

In `scripts/verify-update-signature.test.sh`, replace the fake `minisign` with signatures that the test writes with Node's `crypto` in minisign's format, from throwaway Ed25519 keys. The cases that choose a trusted comment then still run. Each of these fails: another key, a changed archive, a changed trusted comment, a changed byte of the signature, a changed byte of the global signature, unequal key ids, an unknown algorithm, base64 with a space or with nonzero padding bits, a signature with carriage returns before its line feeds, a validly signed trusted comment that is not UTF-8, and a public key that is not UTF-8. Add a fixture: a small file, the `.sig` file that `tauri signer sign` wrote for it with a throwaway key, and that key's public half. `scripts/minisign-verify.mjs` must pass the fixture, so that one case does not depend on the test's own writer. Keep the cases that sign with the real `minisign` when it is installed, so that they check the Node script against `minisign`'s own signatures.

**`scripts/check-launch.sh`.** The script takes an executable. It creates a temporary directory, starts the executable with `HOME` set to that directory and its output written to a file, and waits 30 seconds. It fails, and prints the exit status and the output, if the process has exited by then, or if the output holds `Switchboard can't start`. It then stops the process with `SIGTERM`, and with `SIGKILL` if it is still running five seconds later, and deletes the directory. A release build ignores `SWITCHBOARD_CONFIG_DIR` and the `directories` crate reads `HOME` first, so the temporary `HOME` keeps the config directory, the project store, and the session locks out of any real one. The processes the app starts exit by themselves, so the script stops only the one process. Change `abort_startup` in `lib.rs` to write its dialog's title, `Switchboard can't start`, before its message on standard error, from one constant that both use, because its dialog keeps the process running.

The step catches a release binary that exits, crashes, or reports that it cannot start within 30 seconds of starting, such as one that panics on any thread while the app sets up its state, plugins, or window. Once milestone 4 is built, the 30 seconds also cover the first update check, which runs 15 seconds after launch. It does not catch a failure that only the signed bundle shows, such as a missing entitlement or the hardened runtime refusing a library, nor a window that opens and stays blank.

Do not run the script on the real app on a Mac where Switchboard is running: the single-instance plugin, which release builds register, hands the launch to the running app, and the new process exits. Environment variables set the wait and the grace period, for the test. Add `scripts/check-launch.test.sh` and run it from `make test-scripts`. It runs the script on small shell scripts that stand in for the app. One that keeps running passes, and it is not running afterwards. One that exits with status 0 at once, one that exits with 1, one that aborts, and one that prints `Switchboard can't start` and keeps running each fail, and the last is not running afterwards. One that ignores `SIGTERM` passes, and it is not running afterwards. One that writes its `HOME` to a file shows a directory that did not exist before the run and is deleted after it. The test also checks that `lib.rs` defines the title that the script searches for, so that rewording one of them fails the test.

**`scripts/setup-release-environment.sh`.** The maintainer runs it once, as setup step 5 under "Who does what" says, with the repository slug as its argument. It runs `gh` with the maintainer's own sign-in and passes `--repo` with the slug to every `gh secret` and `gh variable` command. Before its first question, it reads the repository and stops unless `gh` can read it and the signed-in account has admin access to it, so that a maintainer who is not signed in learns it before typing any value. It never prints a password or the content of a key file. It passes every value to `gh` on standard input, never as an argument, because other processes can read a command's arguments: a typed value through a `printf` pipe and a file through redirection, never a here-string, because macOS's bash 3.2 writes a here-string to a temporary file. In order:

1. It prints what it will do: create or update the environment `release`, limited to the branch `main`, with no required reviewer and with administrator bypass off; set the six secrets and the two variables in the table under "Who does what"; and turn on release immutability and Dependabot alerts. It continues only if the maintainer types `yes`.
2. It asks for each value under a first line that starts with the value's exact name, followed by a line that says what the value is and which similar value it is not. For `APPLE_CERTIFICATE` and `TAURI_SIGNING_PRIVATE_KEY`, whose answer is a file's path, the first line also says to type the path of the file, not its contents or a password:
   - `APPLE_SIGNING_IDENTITY`: the full name that `security find-identity -v -p codesigning` prints in quotes and that starts with `Developer ID Application:`, not a name that starts with `Apple Development:` or `Developer ID Installer:`. The script removes quotation marks around the typed name. It takes `APPLE_TEAM_ID` from the parentheses at the name's end, so the maintainer does not type the team id.
   - `APPLE_CERTIFICATE`: the path of the exported `.p12` file, not the `.cer` file downloaded from Apple, which holds no private key. The script reads the file and encodes it as base64 on one line.
   - `APPLE_CERTIFICATE_PASSWORD`: the password set when the `.p12` file was exported, not the Mac's login password.
   - `APPLE_ID`: the email address of the Apple ID that belongs to the developer team.
   - `APPLE_PASSWORD`: the app-specific password labeled "Switchboard notarization", not the Apple ID's own password.
   - `TAURI_SIGNING_PRIVATE_KEY`: the path of the update key's private file, `~/.tauri/switchboard-updater.key` unless the maintainer saved it elsewhere, not the `.pub` file beside it. The script reads the file.
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`: the password set when the update key was generated, not the `.p12` file's password.

   It reads the three passwords without echoing them and keeps their leading and trailing spaces, and it echoes the Apple ID so that a typing mistake is visible. It expands a leading `~/` in a typed path to the home directory. It refuses an answer if the identity does not have the form `Developer ID Application: <name> (<team id>)`, a path is not a regular file, a file is unreadable or empty, the certificate's path ends in `.cer`, the key's path ends in `.pub`, or the answer is empty. It then prints why, without repeating a password, and asks the same question again. End of input stops the script with nothing changed, so that it does not ask again without end.
3. It creates or updates the environment with `gh api -X PUT repos/<slug>/environments/release`, sending no reviewers, a `deployment_branch_policy` with `protected_branches: false` and `custom_branch_policies: true`, and `can_admins_bypass: false`. It sends `can_admins_bypass` every time, because a request without it turns the bypass back on. The field is not in GitHub's REST API description, so if GitHub refuses the request with 422, the script sends it again without the field, and step 6 then prints the browser step. It then reads the environment's branch policies, adds `main` with `type: branch` unless a policy with that name and type exists, and stops if any other policy exists.
4. It sets the six secrets with `gh secret set <name> --env release` and the two variables with `gh variable set <name> --env release`.
5. It reads `repos/<slug>/immutable-releases`, which answers 200 with `enabled: false` or 404 while immutability is off, and turns release immutability on with `gh api -X PUT` on the same path only when `enabled` is not `true`, so that the script can run twice. It turns on Dependabot alerts with `gh api -X PUT repos/<slug>/vulnerability-alerts`.
6. It prints the names that `gh secret list --env release` lists and the names and values that `gh variable list --env release` lists. When the environment's `can_admins_bypass`, read back after step 3, is not `false`, it then prints the browser step: open the repository's Settings, choose Environments and then `release`, clear "Allow administrators to bypass configured protection rules", and click "Save protection rules".

Add `scripts/setup-release-environment.test.sh` and run it from `make test-scripts`. It runs the script with answers on standard input, throwaway files in place of the `.p12` file and the key, and a fake `gh` that records each call's arguments and standard input. It checks that each secret and variable reaches `gh` on standard input with `--env release` and `--repo`, that `APPLE_TEAM_ID` is the team id from the identity, that a quoted identity and a path that starts with `~/` are accepted, that the environment request holds `protected_branches: false`, `custom_branch_policies: true`, and `can_admins_bypass: false`, that no password and no file's content appears in any argument or in the script's output, and that the branch policy, immutability, and alert calls are made. Immutability that is already on gets no `PUT`, immutability reported as `false` or with 404 gets one, and an existing `main` branch policy gets no second one. A password with leading and trailing spaces reaches `gh` unchanged. The browser step is printed only when the read-back shows the bypass on or has no `can_admins_bypass`. An environment request refused with 422 is sent again without `can_admins_bypass`, setup completes, and the browser step is printed. A failed environment request says that nothing was changed, and a failed secret says that the steps that printed `ok` are done. A `gh` that cannot read the repository, and an account without admin access, stop the script before its first question. An answer other than `yes` and an existing branch policy other than `main` each stop the script with no call that changes anything. The first lines of the two questions that take a file name the secret and ask for the file's path. Each of these answers is refused, its reason printed, and the same question asked again, after which a valid answer gives the same `gh` calls as a run with only valid answers: an identity of another form, an empty identity, a missing, empty, or unreadable certificate file, a certificate path that ends in `.cer`, an empty path, an empty Apple ID, an empty answer to each password question, a key's text typed in place of its path, a key path that ends in `.pub`, and three refused answers in a row. No password appears in the output of the run with empty password answers. Input that ends right after `yes`, or after a refused answer, stops the script with no call that changes anything, and input that ends in the middle of a password stops it without printing what was typed. The test reads the script's output through `head -c`, so that a script that asks again without end dies instead of hanging the test.

**`scripts/stage-release-binary.sh`.** The script takes the download directory and the destination path. It fails unless the directory holds exactly one entry, that entry is a regular file named `switchboard-app` and not a symbolic link, and `file -b` on it prints `Mach-O 64-bit executable arm64`. It then copies the file to the destination and sets its mode to 755, because artifact upload does not keep the mode. It never executes the file. Add `scripts/stage-release-binary.test.sh` and run it from `make test-scripts`. In that test, an executable that the test compiles with `clang -arch arm64` is copied to the destination with mode 755. Each of these fails: an empty directory, two files, a file with another name, a symbolic link, a text file, and an arm64 object file that the test compiles with `clang -arch arm64 -c`.

**`scripts/release-manifest.sh`.** The script takes the version, the repository slug, and the path of the `.sig` file, and prints the manifest:

```json
{
  "version": "0.1.0",
  "pub_date": "2026-12-07T18:00:00Z",
  "platforms": {
    "darwin-aarch64": { "url": "<archive url>", "signature": "<content of the .sig file>" }
  }
}
```

The archive URL is `https://github.com/<slug>/releases/download/v<version>/Switchboard.app.tar.gz`, which starts working when the release is published. Add `scripts/release-manifest.test.sh` and run it from `make test-scripts`. It checks that the output is valid JSON, that the platform key is present, and that the signature equals the file's content byte for byte.

**`RELEASING.md`** at the repository root, written as a how-to for a maintainer who has not released software before:

1. To release, open the repository's Actions tab, choose the release workflow, and click "Run workflow". In the form, keep `main` as the branch, and type the version number without a leading `v`, such as `0.2.0`. It must be greater than the newest version on the repository's Releases page that is not labeled Draft. Click the form's "Run workflow" button. The run waits for the tests on that commit if they are still running, then builds, signs, notarizes, checks, and publishes the release. Its last step checks that installed apps can download the new release.
2. To test a release before users get it, check "Keep as draft" in the form. When the run finishes, quit Switchboard, download `Switchboard.dmg` from the draft in a browser, open it, and drag the app to Applications, replacing the installed copy. Run the smoke test listed in the file: the app opens after one confirmation, a project loads, an agent answers a message, and Settings shows the new version. Then open the repository's Releases page, click the pencil icon on the draft to open its edit form, and click "Publish release" at the bottom of the form. Leave the form's other fields as they are. Do not add, replace, or delete the draft's files.

The file also covers these cases:

- **A run that failed or was cancelled before it published, or a draft you will not publish.** Start the workflow again with the same version. The new run deletes that version's draft, if one exists, before it creates the release, and it never changes a published release. Notes you edited on that draft are deleted with it. If the new run fails at the same step, give its URL to an agent.
- **A refused version.** The request check refuses a version that is not greater than the newest published one or whose tag exists, and the publish step refuses it when a release with that version or a greater one was published while the run was building. Start the workflow again with a greater version. If the message says the version is already published, do not start the workflow again for that version, and give the URL of the run that published it to an agent if that run failed.
- **Tests that did not pass.** The message gives the URL of the `hygiene` run. If the run was cancelled, a newer push reached `main`, so start the release again. Otherwise give the URL to an agent.
- **A failed notarization.** The `make release-bundle` step fails, nothing is published, and the step's log shows Apple's reason. Give the run's URL to an agent.
- **A failed check after publishing.** The release is published, but `releases/latest` did not serve it within five minutes. Do not start the workflow again, because the release exists. Give the run's URL to an agent.
- **A bad release.** Delete the release, and publish a fix under a greater version. An app that has downloaded the deleted release and not installed it discards it at its next check, when the manifest names an older version. When no published release remains, the manifest URL returns 404, which the app treats as a failed check, so an app that downloaded the deleted release keeps it and can still install it. An app that has installed it keeps it until the fix arrives, because apps only move to a greater version. The tag name of a deleted release cannot be used again.
- **A lost update key.** Installed apps can never accept another update. Generate a new key, have an agent prepare the pull request that puts its public half in `tauri.release.conf.json`, merge it, replace `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, release, and ask users to download the DMG.
- **A leaked update key.** Replacing the secret does not stop installed apps from trusting the old key. An archive signed with it reaches an app only through a release on this repository. Do these steps in order:
  1. Check the repository's releases, and the GitHub account's sessions and tokens.
  2. Generate a new key into a new file, and leave the two secrets unchanged.
  3. Have an agent prepare a pull request that puts the new public key in `tauri.release.conf.json`, commits the old key's `.pub` file, taken from the overlay's previous value, and changes `release.yml` to pass that file to `scripts/verify-update-signature.sh` with `--pubkey`. Merge it.
  4. Run a release. It is signed with the old key and carries the new public key, so installed apps accept it and then trust only the new key.
  5. Replace `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` with the new key.
  6. Have an agent prepare a pull request that removes `--pubkey` and the `.pub` file. Merge it. Later releases are signed with the new key.

  An app that never installs the release of step 4 cannot verify a later release, so its user has to download the DMG.
- **A leaked certificate key.** Create a new certificate, replace the two certificate secrets, publish a release signed with it, and then revoke the old certificate in the Apple Developer account.
- **A leaked or lost app-specific password.** Revoke it in the Apple ID account, create a new one, and replace `APPLE_PASSWORD` in the `release` environment. Notarization from the Mac uses the same password, so also enter the new one wherever the Mac stores it for `make release-build`.
- **Key storage.** Where each key and password is kept.

**`AGENTS.md`.** In the description of `make test-scripts`, name `scripts/check-release-request.sh`, `scripts/publish-release.sh`, `scripts/check-latest-release.sh`, `scripts/check-launch.sh`, `scripts/setup-release-environment.sh`, `scripts/stage-release-binary.sh`, `scripts/release-manifest.sh`, and `scripts/minisign-verify.mjs`, and remove `minisign` from it and from the description of `make release-build`.

### Definition of done

Before the merge:

- `make check` passes, including the new and changed script tests.

After milestones 1 to 3 are on `main`, the maintainer starts the runs below, and an agent reads each result with read-only `gh`, `git ls-remote`, and `curl` calls:

- A run for a throwaway version, `0.0.2`, with "Keep as draft" checked, passes the `build` job without any secret, including the launch check. If the launch check fails because the hosted runner cannot start the app, and not because of the app, remove the step and `scripts/check-launch.sh` with its test, and report it. The `release` job signs with the Developer ID, notarizes, and passes `scripts/verify-release.sh --notarized` and `scripts/verify-update-signature.sh`, on a binary compiled in the other job. It leaves a draft that holds `Switchboard.dmg`, `Switchboard.app.tar.gz`, `Switchboard.app.tar.gz.sig`, and `latest.json` and names the run's commit as its target, and no tag `v0.0.2` exists.
- An unauthenticated request to `https://api.github.com/repos/shane-kercheval/switchboard/releases` lists no draft.
- The DMG, downloaded from the draft and given a `com.apple.quarantine` attribute as a browser download has, passes `spctl --assess`, `xcrun stapler validate`, and, for the app inside it, `syspolicy_check distribution`, on the maintainer's Mac. This check takes the place of opening the DMG on a second macOS user account, so the dialog at the first open is checked in milestone 5.
- A second run for `0.0.2`, with "Keep as draft" checked, deletes the first draft and leaves exactly one draft for `0.0.2`.
- The environment probe below fails before its step runs.
- The maintainer deletes the `0.0.2` draft from its page.

The environment probe checks that the `release` environment's branch rule withholds the secrets from a run on another branch that an administrator starts. An agent creates a branch from `origin/main`, adds this file as `.github/workflows/environment-probe.yml`, and commits it, with the first three commands below:

```yaml
name: environment-probe
on: push
permissions: {}
jobs:
  probe:
    runs-on: ubuntu-latest
    environment: release
    steps:
      - name: Report whether APPLE_ID is set
        env:
          APPLE_ID: ${{ secrets.APPLE_ID }}
        run: if [ -n "$APPLE_ID" ]; then echo "APPLE_ID is set"; else echo "APPLE_ID is empty"; fi
```

The maintainer then runs the fourth command, which pushes the branch and starts the probe, and the fifth after the run, which deletes the branch:

```sh
git switch -c environment-probe origin/main
git add .github/workflows/environment-probe.yml
git commit -m "Probe the release environment"
git push -u origin environment-probe
git push origin --delete environment-probe
```

## Milestone 4. In-app updates

### Goal

A release build finds a newer release, downloads and verifies it, and shows the Update button. With no active work, a click installs the release and restarts the app. With active work, the button is disabled and says why. A source build does none of this and says so in Settings.

### Implementation

**Dependency and registration.** Add the plugin to the macOS-only dependency table with its default features off and only `native-tls`: `cargo add tauri-plugin-updater --package switchboard-app --target 'cfg(target_os = "macos")' --no-default-features --features native-tls`. Its requests then use macOS's TLS and do not read the macOS proxy settings, and the install still extracts the update archive, because the plugin's macOS dependencies on `tar` and `flate2` do not depend on its features. `source_for` in `update.rs` registers the plugin during `setup` only when the build's config has a `plugins.updater` entry (`app.config().plugins.0.contains_key("updater")`). A source build has no such entry, so it never registers the plugin, and its update state is `unavailable`. A failure to register aborts the start, so a release whose updater config is broken fails the release workflow's launch check.

**State.** `desktop/src-tauri/src/update.rs`, compiled for macOS only like the quit code it shares, owns one update state for the app. It emits every change as the app-wide event `update_state_changed`, carrying the state and a sequence number, and `get_update_state` returns the state, its sequence number, and the running version. The wire type is a `#[non_exhaustive]` enum tagged with `type`, in snake case, with a matching TypeScript union:

| State | Meaning | Update button |
| --- | --- | --- |
| `unavailable` | A source build. The app never checks. | Hidden |
| `idle` | No newer release is known. Carries the time of the last completed check, if any. | Hidden |
| `checking` | A check is in flight and no update is held. | Hidden |
| `downloading { version }` | A newer release was found and is downloading, and no update is held. | Hidden |
| `failed { stage, message }` | A check or a download failed and no update is held. `stage` says which. | Hidden |
| `ready { version, install_error }` | The archive is downloaded and its signature verified. The bytes are held in memory. `install_error` carries the message of a failed install attempt, if there was one. | Shown. Disabled while the window sees active work. |
| `installing { version }` | The user clicked. The app is installing and shutting down. | Shown, busy and disabled |
| `reinstall_needed { message }` | An install failed and the plugin could not put the old app back. | Shown in an error style. A click opens Settings. |

The plugin sits behind two traits, so that the state machine is tested with a scripted source and never touches the network. `UpdateSource::check` returns the newest release when it is newer than the running app. A `Release` has a `version`, a `download` that returns the verified archive, and an `install` that returns `InstallFailure::Failed` or `InstallFailure::PreviousAppNotRestored`. The production implementations wrap `tauri_plugin_updater`.

**Checks.** A release build checks 15 seconds after launch, then every hour, and when the user clicks "Check for updates" in Settings. `0.1.0` checks every six hours, and later releases every hour. `run_schedule` drives the schedule with a Tokio sleep and interval. Tests of the rules call `Updates::check` directly, and one test runs the schedule under a paused clock. The rules:

- A check that finds a newer version moves straight to downloading.
- At most one check or download runs at a time. A trigger that arrives while one is running does nothing.
- A check during `checking`, `downloading`, `installing`, or `reinstall_needed` does nothing.
- In `ready`, the state stays `ready` with the held version through a check and through the download of a newer version, so the button stays visible while the held release is still offered. The held bytes and version are replaced only when the newer download succeeds. A failed check or download in `ready` changes nothing.
- In `ready`, a completed check that offers no update, or offers a version lower than the held one, discards the held update. The state moves to `idle`, or to `downloading` for the lower version. Deleting a published release therefore withdraws it from an app that has downloaded it and not installed it.
- A failed check or download with nothing held moves to `failed`, and the next scheduled check tries again. A manifest URL that returns 404 is a failed check like any other.
- A check that runs longer than 30 seconds and a download that runs longer than 10 minutes are cancelled and count as failed, so a request that never returns cannot stop every later check. The plugin sets no timeout by default, so wrap the trait's `check` and `download` calls in `tokio::time::timeout`. The `install` call gets no deadline. The app crate's tests already enable Tokio's `test-util` feature, so a test of a deadline pauses the clock and does not wait.
- Starting an install discards any check or download in flight. Its result is ignored when it arrives, whichever state the install ends in, and the next scheduled check finds the version again.

**Work intake.** Add a small shared value to `lifecycle.rs`, held in `AppState`, with three states: open, updating, and shutting down. While it is not open, the app refuses new work in three places:

- **Turns.** Add the value to `DispatchDeps`, so the compiler points to each place that builds one. At the top of `ProjectDispatchContextFactory::preflight`, refuse the turn unless the value is open, with the text "Not sent: Switchboard was installing an update. Send it again." or "Switchboard is shutting down."
- **Workflow runs.** `register_live_run` reads the value while it holds the `workflow_runs` lock, and returns an error in place of inserting.
- **Forwards.** `forward_message_inputs` and `forward_prompt_inputs` read the value inside the same lock acquisition as their insert into `forwards`, and return an error in place of inserting. The window's forward commands and agent access both register through these two functions, so the check covers both.

The error for a workflow run or a forward is a new `AppError` variant whose text is "Not started: Switchboard was installing an update. Start it again." or "Switchboard is shutting down."

The read sits inside the lock for workflow runs and forwards because the install sequence closes intake and then reads both maps under those locks. A registration therefore either lands before that read and counts as active work, or finds intake closed.

The shared shutdown sets the value to shutting down as its first step, for Quit and for an update alike, and reads the lists of projects and agents to drain only after that step. An agent that is created or loaded during the shutdown is then either on the drain's list or unable to start a turn. `WorkIntake::close` keeps the stronger of the two closed states, so an update's close never replaces a shutdown's. The steps that need no `AppHandle` are one function in `commands.rs`, `shut_down_all_work(state: &AppState, stop_agent_access: impl Future<Output = ()>)`, in this order: setting the value, cancelling forwards, cancelling every registered workflow run, awaiting `stop_agent_access`, reading the lists, the drain, and the release of the instance locks. Runs are cancelled before agent access stops, so a step that ends meanwhile ends its run cancelled instead of failing on the closed intake. A test passes a future that does nothing, and so runs the shutdown without an `AppHandle`. Without the first step, a message sent from the window during Quit's drain reaches an agent whose slot was already dropped, creates a new actor, and starts a turn that nothing drains.

**Active-work check.** Add `Dispatcher::has_any_pending_work`, which asks every actor slot the dispatcher holds and counts a closing slot as work. `app_has_active_work` calls it in place of its loop over `agents_by_id`, so that the check also counts an agent that `begin_maintenance` has removed from that map while its project's folder is changed or its project is deleted. Quit uses the same function and gets the same correction. Move the function's body into a function of `&AppState`, so that tests reach it without an `AppHandle`.

**Commands.** `get_update_state`, `check_for_update`, and `install_update` are thin `#[tauri::command]` shims, registered on macOS only. `check_for_update` starts a check and returns without waiting for it. `install_update` rejects with a typed error, tagged with `type` in snake case: `active_work`, `not_ready`, or `install_failed`, each with a `message`. The window chooses what to show from `type`, never from `message`.

**Install and restart.** `install_update` is valid only in `ready`, and returns `not_ready` in any other state. Its `install_update_impl` function in `update.rs` takes the active-work check as a parameter, so that tests script the check's answers. It runs these steps inside the command's own future, which Tauri runs to completion:

1. Call `QuitCoordinator::begin`. If it returns false, a quit or another install is in progress, so return `not_ready`. From here until the install succeeds in step 6, hold a guard that, when dropped, does three things in this order. If the state is still `installing`, it returns the state to `ready` with an `install_error` that says the install did not finish. It sets work intake to open. It calls `coordinator.cancel()`.
2. Check for active work. If there is any, return `active_work`. Intake was never closed, so nothing was refused. The state stays `ready`.
3. Set work intake to updating.
4. Check for active work again. If there is any, return `active_work`.
5. Move to `installing`, and discard any check or download in flight.
6. Call the plugin's install with the held bytes through `tauri::async_runtime::spawn_blocking`, and await it with no timeout. On an error, return to `ready` with `install_error` set, or move to `reinstall_needed` if the error is `PreviousAppNotRestored`, and return `install_failed`. On success, disarm the guard.
7. Call `coordinator.begin_shutdown()` and run `finish_orderly_shutdown(app, AfterShutdown::Restart)` in `lib.rs`, the orderly shutdown that Quit runs with `AfterShutdown::Exit`. The two share everything up to and including `approve_exit`, and differ only in the last call.
8. Write the restart marker, then call `app.request_restart()`.

These rules in the sequence must hold:

- **The first check runs while intake is open.** A turn that was running, starting, or queued when the check began makes it return true unless the turn has ended since, and so does a workflow run or forward that is still registered. The sequence then returns before it closes anything, so it never refuses that work.
- **The second check runs after intake closes.** It finds a turn that passed `preflight` after the first check asked its agent. A turn whose `preflight` read intake as open and is still waiting for its session lock is found too, because the actor answers the check only once that turn is running. Such a turn can start after intake closes. The second check then returns true, so the install does not begin.
- **Work that arrives after the first check has asked its agent is new work, and may be refused.** That holds even when the second check then refuses the install because of other work.
- **A forward whose message is composed and not yet sent can be refused.** A forward leaves `forwards` once its message is composed, and its caller sends that message to the target agent afterwards. If the first check runs in between, it finds no work, and the message's turn is refused at `preflight` with the "Not sent" text, so the user forwards again.
- **The guard covers every exit between steps 1 and 6**, including an error that the steps above do not name. Without it, such an exit would leave the coordinator in `Checking` and intake closed, so Quit would do nothing and every send would be refused until a force quit. After step 5 it would also leave the state `installing`, so the Update button would stay busy and no check would run.
- **The guard calls `cancel()` last.** No other install can start while the coordinator is held. If the guard released it first, a second click could start a new install, and the first guard would then reopen work intake or reset the state while that install runs.
- **`begin_shutdown` is called only after the install succeeds**, because `cancel()` cannot reset the coordinator once shutdown has begun. It cannot return false here, because only the install holds `Checking`. If it does, log an error and continue to the restart.
- **The exit is approved before the restart is requested**, because the `ExitRequested` handler otherwise starts a quit confirmation for an exit it cannot prevent.

While the update holds the coordinator, a Quit does nothing. After a refused click or a failed install, Quit works again.

**Window after the restart.** Tauri relaunches a bundled app with `open -n -g`, which starts it without bringing it to the front, so the window may open behind the app the user was in. An `open` of a running app's bundle brought the debug app to the front on 2026-12-09, and no run has shown whether the relaunched app's own request to come to the front, which tao makes at launch and `show_main_window` makes again, does. The update therefore writes an empty file, `update-restart`, in the config directory just before it requests the restart. A startup that finds the file deletes it and, once the window is shown, spawns `/usr/bin/open <bundle>` on its own bundle with standard input closed, and reaps that process on its own thread without waiting for it. Launch Services then brings the running app to the front, and in the debug app on 2026-12-09 the relaunched copy was in front 3 seconds after the old process exited. The bundle is the `.app` that holds the running executable at `<name>.app/Contents/MacOS/<binary>`, and an executable outside a bundle, as under `make dev`, opens nothing. `update/restart_marker.rs` holds the file's path, `end_process`, which writes the file only for `AfterShutdown::Restart` and before it calls the restart, and `bring_forward_after_update`, which takes the file and passes the bundle to the open function it is given, so tests reach all three without an `AppHandle` and without starting `open`. A file that cannot be written or deleted, and an `open` that cannot be started, are logged, and the restart and the startup go ahead. A file that a restart left behind only brings the window to the front at the next launch, which a launch from Finder or the Dock does anyway.

**Update button.** `desktop/src/lib/components/ui/UpdateButton.svelte` is the look only: the icon-button class, the ready, busy, and error looks, and a tooltip that wraps and keeps line breaks. A disabled button sets `aria-disabled` rather than `disabled`, so its tooltip still opens, and the tooltip's text is also the button's accessible name. The button's `onclick` replaces the tooltip trigger's own click handler, so the tooltip stays open through a click and a refusal's text replaces the old text in place. `desktop/src/lib/components/UpdateControl.svelte` wires the look to the update store: it chooses the look, whether the button is disabled, and the text from the state, and a click calls `requestInstall()`, or in `reinstall_needed` opens Settings at General. All the wording of the button and the Settings row is in `desktop/src/lib/updateCopy.ts`. Outside Settings, `UpdateControl` renders in two places:

- In the sidebar header in `ProjectsSidebar.svelte`, immediately to the left of the settings icon.
- In the title bar in `App.svelte`, whenever Settings is closed and the sidebar header is not showing. That includes the welcome screen with no projects, where no settings icon renders.

The button follows the state table. Its tooltips:

- Enabled: "Update to <version> and restart".
- Disabled for active work: "Version <version> is ready. Switchboard can update once no agent or workflow is running."
- After a failed install: the error on one line and "Click to try again." on the next, because the plugin's error text may not end in a period. The button stays clickable.
- After the backend refuses a click for active work: the same text as the disabled state, and the button stays clickable.
- While the install call is in flight, and in `installing`: "Installing <version>…", busy and disabled.
- In `reinstall_needed`: "The update could not be installed. Click to see what to do."

For the disabled state, the activity observer that `workspace.svelte.ts` already runs exports one value, `anyProjectBusy`, which is true while any project is not idle. There is no second scan of the transcripts: the observer's pass is the app's most frequently re-run reactive code. The backend checks in steps 2 and 4 are the authority, because the window does not see work in a project it never loaded. When `install_update` returns the active-work error, the button shows the active-work text and stays enabled, so that the next click asks the backend again. Only the window's own observation disables the button. A refusal must not disable it, because work that the window does not see can end without any event that would enable the button again.

The update state is in a small frontend store, `desktop/src/lib/state/updates.svelte.ts`, that listens for the change event and then calls `get_update_state`. The event can arrive before the reply, so the store keeps whichever has the higher sequence number. The store also holds the two rules every copy of the button shares:

- `requestInstall()` marks an install as requested, clears the last refusal, and calls `install_update`. On an `active_work` error it records the refusal at the current sequence number, so the refusal lasts until the state changes or the next request. It logs any error other than `active_work` and `install_failed`. A failed install reaches the window as a state change, to `ready` with its `install_error` or to `reinstall_needed`.
- `waitingForWork()` says whether a held update is waiting for work to end, and why: `running` while `anyProjectBusy` is true, which disables the button, `refused` after a refusal at the current sequence number, which leaves it enabled, and null otherwise, including outside `ready` and while an install request is in flight.

**Settings.** `UpdateSettings.svelte`, the first row of the General section of `SettingsView.svelte`, shows the running version and the update state in words, with a "What's new" link to the release's page on GitHub when a version is known. Its "Check for updates" button shows in `idle`, `checking`, `downloading`, and `failed`, and is disabled while a check or a download runs. It is hidden in `ready`, because a check that finds the held version changes no state, so the row could show no progress. In `ready` and `installing` the row holds the same `UpdateControl` as the header, and in `ready`, whenever `waitingForWork()` is not null, it adds "Switchboard can update once no agent or workflow is running." A failed check or download says which one failed and that Switchboard tries again later on its own, followed by the error. In a source build the row shows the version and says that this copy was built from source and updates by pulling and rebuilding.

After a failed install, the row adds a sentence with the two likely causes: the app is not in the Applications folder, or the administrator password prompt was cancelled. In `reinstall_needed`, the row says that the installed copy may be damaged and that the user should download Switchboard again before quitting, with a link to the latest release.

**Seeing it in development.** A source build never reaches `ready`, so a debug build reads `SWITCHBOARD_FAKE_UPDATE`. Set to `ready`, `failed`, or `reinstall`, it makes the app use a fake source that offers the running version with its patch number increased by one, and whose download succeeds at once. With `ready` the fake's install succeeds, with `failed` it returns `InstallFailure::Failed`, and with `reinstall` it returns `InstallFailure::PreviousAppNotRestored`. The fake's install changes nothing on disk. In `make dev`, a click on Update restarts the binary outside the Tauri CLI that started it, so see the restart with `make debug-app`. Release-profile builds ignore the variable.

**Docs.** In the README's Install section, two sentences say that a downloaded copy requests a small update file from GitHub shortly after it starts and every hour, downloads the new version when that file names one, and sends nothing about the user's projects, and that a copy built from source makes neither request. In `AGENTS.md`'s "Releases" section, a rule says not to change the update public key or the update URL.

### Tests

- Rust unit tests on the state machine with the fake:
  - No newer release ends in `idle` with a check time.
  - A newer release ends in `ready`.
  - A failed download with nothing held ends in `failed`, and the next check retries.
  - A check during `ready` for the same version downloads nothing.
  - A newer version found during `ready` keeps the state `ready` throughout and replaces the held version only when its download succeeds.
  - A failed download during `ready` keeps the held version.
  - A check during `ready` that offers no update discards the held update and ends in `idle`.
  - A check during `ready` that offers a version lower than the held one discards the held update and downloads the offered version.
  - An `unavailable` build ignores every check.
  - `install_update` outside `ready` returns an error.
  - `install_update` with active work at the first check returns the active-work error, never closes work intake, leaves the state `ready`, and leaves `QuitCoordinator::begin` able to succeed.
  - With the active-work check scripted to answer false and then true, `install_update` returns the active-work error, sets work intake back to open, and leaves `QuitCoordinator::begin` able to succeed.
  - An error injected between steps 1 and 6 leaves work intake open and `QuitCoordinator::begin` able to succeed. When it is injected after step 5, the state is `ready` with `install_error` set.
  - A failed install returns to `ready` with `install_error`, leaves work intake open, does not run the shutdown, and leaves `QuitCoordinator::begin` able to succeed.
  - `PreviousAppNotRestored` ends in `reinstall_needed`, with work intake open and `QuitCoordinator::begin` able to succeed.
  - A second `install_update` during `installing` does nothing.
  - A trigger that arrives while a check or download is running starts nothing.
  - A check that never returns ends in `failed` when its deadline passes, and the next trigger starts a new check.
  - A download that never returns while an update is held leaves the state `ready` with the held version when its deadline passes, and the next trigger starts a new check.
  - A download that was in flight when an install started is ignored when it completes: during `installing`, in `reinstall_needed`, and in `ready` after a failed install.
  - Under a paused clock, the schedule checks 15 seconds after launch and then every hour.
  - `install_update` during a quit returns `not_ready` and leaves the quit, work intake, and the state as they were.
  - An install that does not finish resets its state before it reopens work intake and releases the coordinator.
  - Only the release config registers the plugin.
  - The development fake offers the running version with its patch number increased by one, and installs as its value says.
- A test of `WorkIntake`: it reopens after an update and never after a shutdown, and an update's close does not replace a shutdown's.
- A test of the shared shutdown function: a workflow run whose step ends while agent access stops ends cancelled.
- Rust unit tests of the restart marker: `end_process` writes it before it calls the restart and writes none for Quit, and a restart goes ahead when the marker cannot be written. A startup that finds the marker deletes it and opens the bundle that holds the executable, a startup outside a bundle deletes it and opens nothing, and a startup without it opens nothing and logs nothing. A marker that cannot be deleted is logged and still counts. Only an executable at `<name>.app/Contents/MacOS/<binary>` has a bundle, an `open` that cannot start is logged, and `open` receives the bundle path as its only argument.
- A test with the mock harness: with a message queued behind a running turn, `install_update` returns the active-work error, and the queued message runs after the turn ends.
- A test of `install_update` with the real dispatcher and the mock harness. The active-work check passed in is the real one, wrapped so that after its first answer the test sends a message to an agent that has no actor and waits for that turn to start. The install returns the active-work error, work intake is open again, and the turn runs until the test cancels it.
- A test of `preflight`: it refuses with each of the two texts while work intake is not open, and passes when it is open.
- Tests of `register_live_run` and of both forward registrations: each returns the error and inserts nothing while work intake is not open.
- A test that a forward made through agent access (`ops::send::forward`) while work intake is not open returns the error and leaves `forwards` empty.
- A dispatcher test that `has_pending_work` is true from the moment `send_message` returns until the turn has ended, including before the turn has started. The existing test, `pending_work_covers_the_running_turn_and_its_queue`, covers a running turn and a queued one.
- A dispatcher test with the factory's `preflight` held open: a `has_pending_work` call made while the actor is inside `preflight` returns only after `preflight` is released, and it returns true. Give the turn `MockScenario::AwaitCancellation`, so that it is still running when the actor answers. A turn that ends at once can end first, and the call then returns false.
- A test that the active-work check counts the running turn of an agent that is absent from `agents_by_id`.
- A test of the shared shutdown function with the mock harness, run without an `AppHandle`: while the drain is still waiting on one agent's turn, which the test holds open, a send to an agent that has no actor is refused with the shutting-down text and starts no harness process. The test fails if the shutdown closes work intake after the drain.
- Component tests that mock `invoke` and `listen`:
  - The button is absent in `idle`, `unavailable`, `downloading`, and `failed`.
  - It is absent for a state type it does not know.
  - It appears when a `ready` event arrives, including when the event arrives before `get_update_state` resolves.
  - It is disabled with the active-work tooltip while a project is not idle, and enabled when all are idle.
  - A click invokes `install_update`. The active-work error shows the active-work text and leaves the button enabled, and a second click invokes `install_update` again.
  - The busy state disables the button.
  - A failed install shows the plugin's error and "Click to try again." on separate lines, and stays clickable.
  - Its accessible name follows its tooltip.
  - A refusal from one copy of the button shows in every copy.
  - It renders in the sidebar header just left of the settings icon, in the title bar once the sidebar collapses, on the welcome screen with no projects, and in the Git view, and no copy outside the Settings row shows while Settings is open.
- Store tests of `requestInstall()` and `waitingForWork()`: the request is marked until the call ends, an `active_work` refusal is recorded at the current sequence number, the next request clears it before it calls the backend, no other error leaves a refusal, and a failed first read of the state still lets later events apply.
- The Settings row renders each state, hides "Check for updates" in `ready`, disables it while a check or a download runs, shows the waiting sentence while a project is busy and after a refusal, and its button invokes `check_for_update`.

### Definition of done

- `make check` passes.
- In `make dev` with `SWITCHBOARD_FAKE_UPDATE=ready`, the button shows to the left of the settings icon with the projects sidebar open, in the title bar with it collapsed, and on the welcome screen. With an agent mid-turn the button is disabled with its tooltip, and it becomes enabled when the turn ends.
- Run `make debug-app`, quit the instance that it opens, and open the app again with `open --env SWITCHBOARD_FAKE_UPDATE=ready "<path to the debug app>"`, so that the variable reaches a new process. A click with no active work shuts the app down and relaunches it, and `lsappinfo info -only name "$(lsappinfo front)"`, run with the screen unlocked, names the relaunched app. The relaunched process inherits the variable, so the button shows again.
- In the same app launched with `failed`, a click shows the error, a second click fails again, a message sent afterwards gets an answer, and Quit still quits.
- A source build installed by `make deploy` shows no button, makes no request to GitHub, and shows the built-from-source text in Settings.

## Milestone 5. First release and end-to-end check

### Goal

A private draft build updates itself to the first published release, `0.1.0`, with every permission intact. The README then points to that release.

### Implementation

The maintainer runs these steps on their own macOS account, following `RELEASING.md` for each release. Throughout, quit a copy before replacing its bundle.

1. **Build a private draft, `0.0.9`.** Run the release workflow for `0.0.9` with "Keep as draft" checked, and do not publish the draft. An agent records the draft's target commit. Download the draft's DMG through the browser, install the app from it, and keep the DMG file. Record that the first open asks once whether to open an app downloaded from the internet and shows no malware warning. Record whether macOS asks for the Keychain password at the first launch, and if it does, click "Always Allow". An agent saves the output of `codesign -d -r- /Applications/Switchboard.app` to a file, because the update replaces this app.
2. **Use the draft build.** Store a credential by adding Tiddly's prompt server, `https://prompts-mcp.tiddly.me/mcp`, as a prompt provider, signed in with OAuth or with a Tiddly Personal Access Token as its Bearer token, and render one of its prompts, for example by sending it to an agent. Tiddly rejects a request without the credential. Turn on notifications and receive one, and use "Resume in terminal" once.
3. **Build `0.1.0` as a draft.** Run the release workflow for `0.1.0` with "Keep as draft" checked, with no merge to `main` since the `0.0.9` run, so that its code differs from `0.0.9` only in the version and the updater people will depend on is the one this check exercises. An agent confirms that the `0.1.0` draft's target is the commit recorded in step 1. The run deletes the `0.0.9` draft, because it is a draft of a lower version, and the saved DMG stays the copy of `0.0.9`. An agent drafts the release notes for `0.1.0`, which step 4 sets as the release's description. Check its DMG without opening the app, so that the `0.0.9` app in `/Applications` stays installed. An agent downloads the DMG through the releases API and gives it a `com.apple.quarantine` attribute, as a browser download has. The agent then checks the DMG and the app inside it with `spctl`, `xcrun stapler validate`, and `syspolicy_check distribution`, and checks that the app's designated requirement equals the installed `0.0.9`'s. Confirm that the `0.0.9` app offers no update while `0.1.0` is a draft. No release is published yet, so the manifest URL returns 404: Settings shows a failed check, and no Update button appears.
4. **Publish `0.1.0`** through the REST API. With the maintainer's approval, the orchestrating agent runs `gh api -X PATCH repos/shane-kercheval/switchboard/releases/<id>` with `draft=false`, `make_latest=true`, and the release notes as the body. Before publishing, an agent reads the draft's stored target. After publishing, the agent confirms that the tag `v0.1.0` points at the `0.1.0` run's commit and runs `scripts/check-latest-release.sh 0.1.0 shane-kercheval/switchboard`. Then run the checks below in the `0.0.9` app. If a check fails, delete the `0.1.0` release at once, so that the `releases/latest` URLs stop serving it. The tag of a deleted release cannot be used again, so the fix is released as `0.1.1`.
5. **Finish.** Merge the documentation changes below as their own pull request.

**README.** Rewrite the Install section so that it leads with the download link, says that the download is for Apple silicon Macs, lists the macOS versions the release was tested on, and describes the one-time confirmation on first open and how updates arrive. Say that Intel Macs have no download and that building from source on Intel is untested. Move the build-from-source steps under a heading for contributors, and remove the sentence that a download is planned.

**System design.** In section 10, change the macOS line to say that the app is a DMG download from GitHub Releases that updates itself.

### Definition of done

- After `0.1.0` is published, the `0.0.9` app's next check finds it, and the Update button appears once the download finishes.
- With an agent mid-turn, the button is disabled. Not checked in the release build, because Update was clicked before a turn was started; the jsdom tests cover it.
- A click restarts the app into `0.1.0`, and its window is in front. Settings shows `0.1.0`, and with no development build running, `pgrep -u "$USER" -x switchboard-app` prints exactly one process id.
- After the update, the app starts without a Keychain prompt. Rendering one of the provider's prompts, without entering the credential again, succeeds and raises no Keychain prompt. The provider rejects a request without the credential, so success shows that the new process read it from Keychain. A notification still arrives, and "Resume in terminal" raises no new permission prompt.
- An agent that answered a message before the update answers a new one after it, in the same session.
- `codesign -d -r-` prints the same designated requirement for both versions.
- Projects, agents, and conversations are unchanged after the update.
- The README's download link returns the `0.1.0` DMG.

If Keychain asks again after the update, stop and report it with both versions' `codesign -d -r-` output and whether "Always Allow" was clicked at the earlier prompt. Do not try to fix it within this plan.

## Out of scope

- A release build for Intel Macs.
- A way to install an update while agents are working.
- Keeping a forward registered until its message is queued, so that an install never refuses it.
- A minimum macOS version in the app bundle.
- A Homebrew cask. If one is added later, it declares `auto_updates true`, which tells Homebrew to leave upgrades to the app.
- Windows and Linux builds.
- The Mac App Store. Its sandbox forbids starting the harness command-line tools and reading their files.
- Distribution of the iOS app.
- A setting that turns off automatic update checks, a pre-release update channel, release notes shown inside the app, and download counts or any other telemetry.
- A website or a custom domain.
