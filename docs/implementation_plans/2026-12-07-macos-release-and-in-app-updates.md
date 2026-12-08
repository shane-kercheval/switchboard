# macOS release and in-app updates

**Status:** proposed · **Created:** 2026-12-07

This plan makes Switchboard installable without building it. A person downloads `Switchboard.dmg` from this repository's GitHub Releases, drags the app to Applications, and opens it. When a newer release exists, the running app downloads it and shows an Update button. Clicking the button installs the release and restarts the app. A GitHub Actions workflow builds each release, signs it with an Apple Developer ID, notarizes it, and uploads it when the maintainer pushes a version tag.

This plan replaces milestones 2 to 5 of [macOS Release and Distribution](2026-05-30-macos-release-distribution.md), which were never built. Milestone 1 of that plan, the separate config directories for development and installed builds, is implemented and stays as it is. The design being implemented is the "Distribution: signed native binaries" part of [system design](../system-design.md) section 10.

Read the repository's [working rules](../../AGENTS.md) and [UI conventions](../ui-conventions.md) before starting.

## Outcomes

- **Install.** The README links to `https://github.com/shane-kercheval/switchboard/releases/latest/download/Switchboard.dmg`. The download runs on Apple silicon Macs. The first time a downloaded copy is opened, macOS asks once whether to open an app downloaded from the internet. That confirmation is normal for every notarized download.
- **Update.** An Update button appears to the left of the settings icon once a newer release has been downloaded and verified. Clicking it installs the release and restarts Switchboard. The button is disabled while any agent, workflow, or forward is active, so an update never cancels work.
- **Permissions carry over.** A user approves Keychain access, notifications, and control of Terminal once. Later releases do not ask again, because every release is signed with the same Developer ID.
- **Release.** The maintainer bumps the version, pushes a tag, approves the workflow run, tests the resulting draft, and publishes it.
- **Build from source.** `make deploy` keeps working for contributors. A build from source never checks for updates.

## Terms

- **Release build:** a build made by `make release-build`: for Apple silicon, signed with a Developer ID, and able to update itself.
- **Source build:** any other build, such as `make deploy` or `make dev`.
- **Update archive:** `Switchboard.app.tar.gz`, the compressed app bundle that an installed app downloads. Its signature file is `Switchboard.app.tar.gz.sig`.
- **Update manifest:** `latest.json`, a small file on each release that gives the release's version, the URL of its update archive, and the archive's signature.
- **Update key:** the key pair that signs update archives. It is separate from the Apple certificate. The app holds the public key and refuses an archive that the private key did not sign.
- **Active work:** what `app_has_active_work` in `lib.rs` reports, which is the check Quit uses: a running workflow, a forward in flight, or an agent with a running or queued turn.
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
| The release workflow has two jobs. One compiles with no secrets, and the other signs and publishes. | Code that runs during compilation, such as a dependency's build script, cannot read the signing keys or publish a release, because each job runs on its own machine. |
| The workflow creates a draft release, and the maintainer publishes it. | Installed apps read the manifest from the latest published release, so the maintainer can test the draft's DMG before any app is offered the update. |
| The signing keys are secrets of a GitHub environment that requires the maintainer's approval and accepts only `v*` tags. | A workflow run cannot read the keys until the maintainer approves that run. Pull requests from forks never receive secrets. |
| The release workflow restores no build cache and pins every action to a commit. | Nothing that another workflow run wrote should be able to reach a signed binary. |
| The job that holds the signing keys installs nothing except the packages in the pnpm lockfile. | Any program that runs in that job can read the keys. |
| A private draft build updates itself to the first published release before the README links to that release. | The updater that users receive is then one that has completed an update, and a failed check leaves time to delete the release before the README sends anyone to it. |

## Who does what

If you are an agent implementing this plan, you write the code, scripts, workflow, and docs. You do not create or read signing keys, add secrets, push tags, or publish releases. Those steps belong to the maintainer. Where a check in a milestone needs one of them, prepare everything else and give the maintainer the exact command to run.

The maintainer does this setup once:

1. Create a Developer ID Application certificate in the Apple Developer account, install it in the login keychain, and export it with its private key as a password-protected `.p12` file.
2. Create an app-specific password for the Apple ID. Apple's notary service accepts it in place of the account password.
3. Generate the update key with `pnpm --dir desktop tauri signer generate -w ~/.tauri/switchboard-updater.key`, and set a password. The public key goes into `tauri.release.conf.json` in milestone 2.
4. In the repository's GitHub settings, create an environment named `release`. Limit it to tags that match `v*`, require the maintainer as reviewer, leave "Prevent self-review" off because the maintainer both pushes the tag and approves the run, turn off "Allow administrators to bypass configured protection rules" so that no run reaches the keys without an approval, and add the values below.
5. Add a tag ruleset that lets only repository admins create, move, or delete tags that match `v*`.
6. In the repository's settings, turn on release immutability and Dependabot alerts.
7. Add a passkey to the GitHub account that owns the repository, and sign in with it.
8. Store the `.p12` file, the update key's private half, and both passwords in a password manager. If the update key is lost, installed apps can never accept another update, and every user has to download a new DMG by hand.
9. Install `minisign` with `brew install minisign`. `scripts/verify-update-signature.sh` needs it.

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
- **GitHub.** The `releases/latest` URLs skip drafts and pre-releases. Each job of a workflow runs on its own fresh machine, and a job that does not name an environment does not receive that environment's secrets. Steps of one job share a machine on which every step can become root, so a secret given to one step is not safe from another step of the same job. `actions/checkout` stores the job's token in `.git/config` unless `persist-credentials: false` is set. A repository administrator can start an environment's job without the required approval unless "Allow administrators to bypass configured protection rules" is turned off. Artifact upload does not keep a file's mode. `gh` reads its token from `GH_TOKEN` in a workflow step and fails without it. With release immutability on, the files of a published release cannot be added, replaced, or deleted. The release itself can be deleted, and its tag name can then never be used again. A draft becomes immutable when it is published.
- **Apple.** `CFBundleShortVersionString` is three integers separated by periods. The file-based Keychain records which apps may read an item by their designated requirement.

Tested on 2026-12-08 in throwaway directories:

- pnpm 11.1.1 runs a `.pnpmfile.cjs` at the workspace root on `pnpm --dir <package> exec` and on `pnpm install --ignore-scripts`, and does not run it on `pnpm install --ignore-scripts --ignore-pnpmfile`.
- rustup 1.29.0 runs the `cargo` of a toolchain that `rust-toolchain.toml` names by absolute `path`, for `cargo metadata --no-deps` as for any other Cargo command. It refuses a relative `path`.
- rustup 1.29.0 takes the toolchain from the nearest `rust-toolchain` or `rust-toolchain.toml` file, starting in the directory the command runs in and going up. In a directory that holds both files, it uses `rust-toolchain`. The rustup book's [Overrides](https://rust-lang.github.io/rustup/overrides.html) page gives the full order: a `+<toolchain>` argument, `RUSTUP_TOOLCHAIN`, then the nearest directory override (`rustup override set`) or toolchain file, then the default toolchain.
- GNU Make 3.81, the version macOS ships, reads `GNUmakefile` in preference to `Makefile` when a directory holds both. The GNU Make manual's [Makefile Names](https://www.gnu.org/software/make/manual/html_node/Makefile-Names.html) page says that make tries `GNUmakefile`, `makefile`, and `Makefile`, in that order.

Not verified. Each one has a check in a milestone, and a failed check is a reason to stop and report:

- A Developer ID signature keeps Keychain's "Always Allow" across updates. This follows from the designated requirement of a Developer ID app, which names the bundle identifier and the team, and both are the same in every release. An item that an ad hoc build created is expected to prompt once on the first launch of a Developer ID build. Milestone 5 checks both.
- The notification permission and the permission to control Terminal persist across updates.
- `tauri bundle`, run in one job on a binary that `tauri build --no-bundle` compiled in another, produces the app, the DMG, the update archive, and its signature. Milestone 3's first run checks it.
- The single-instance plugin lets the relaunched process start after an update.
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
- `release-bundle` stops if `SIGNING_IDENTITY` is empty or only whitespace, if `TAURI_SIGNING_PRIVATE_KEY` is empty or unset, or if some but not all of `APPLE_ID`, `APPLE_PASSWORD`, and `APPLE_TEAM_ID` are non-empty, because with only some of them the build would skip notarization and still pass its checks. It then runs the key check, and `scripts/check-bundle-hooks.sh` on `desktop/src-tauri` and the overlay, and stops if either fails, because a bundle hook would run on the machine that holds the keys. It does not depend on the pnpm install stamp, so it never starts an install, and the release job in milestone 3 decides how dependencies are installed. It bundles the binary that `release-compile` built and does not check that the binary comes from the same commit, version, and overlay, so run both on one checkout. From `desktop/`, it runs the Tauri CLI's entry script, `./node_modules/@tauri-apps/cli/tauri.js`, with Node: `tauri bundle --target aarch64-apple-darwin --bundles app,dmg` with the overlay as `--config`. The `Makefile` names that command `TAURI_CLI` and expands it unquoted, so the path is relative: the shell would split an absolute path where the checkout's path holds a space. The target does not run pnpm, because pnpm runs a `.pnpmfile.cjs` from the repository on `pnpm exec` too. The command's environment differs from the caller's in these variables:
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

**`scripts/verify-update-signature.sh`.** The script takes the update archive and its `.sig` file, and needs `minisign`. It verifies the signature against the public key in `tauri.release.conf.json`, or against the `.pub` file given with `--pubkey <file>`. Tauri stores both as base64 of minisign's text format, and the updater decodes them exactly as written, so the script fails unless the `.sig` file is standard base64 on one line, then decodes each and runs `minisign -V`. The first tab-separated field of the trusted comment that starts with `version:` must hold the workspace version, because the updater reads that field and rejects a signature that records another version or none. The release workflow does not run this script. The maintainer runs it on the files downloaded from each draft.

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

Pushing a tag `vX.Y.Z` produces a draft GitHub Release that holds the DMG, the update archive, its signature, and the update manifest. Publishing the draft is the only step that makes the release visible to users and to installed apps.

### Implementation

**`.github/workflows/release.yml`.** The workflow is triggered by `push` of tags matching `v*`, and has two jobs on `macos-15`. Both set up pnpm, Node, and Rust the way `hygiene.yml` does, without `rust-cache` and without the pnpm cache. Both check out the tag with `persist-credentials: false`. Pin every action to a commit SHA. Give each job `timeout-minutes: 60`, so that a notarization request that never returns does not hold a runner for GitHub's six-hour default. Never add a `pull_request_target` trigger to this file.

Job `build` names no environment and has `permissions: contents: read` and `actions: read`. Its steps:

1. Fetch `main`. Fail unless the tagged commit is an ancestor of `origin/main`, unless the tag is `v` followed by the workspace version, and unless the newest run of the `hygiene` workflow that a push to `main` started for the tagged commit concluded `success`. The last check calls `gh`, so set `GH_TOKEN: ${{ github.token }}` on this step and on no other step of this job.
2. Run `make install`, then `make release-compile`.
3. Upload the compiled executable, `target/aarch64-apple-darwin/release/switchboard-app`, as a workflow artifact that holds that one file, with a one-day retention.

Job `release` has `needs: build`, `environment: release`, and `permissions: contents: write`. GitHub starts it only after the maintainer approves. It runs no compiler, no frontend build, and no install script, it installs nothing except the packages in the pnpm lockfile, and it never executes the file that the `build` job produced. Its steps:

1. Run `pnpm install --frozen-lockfile --ignore-scripts --ignore-pnpmfile` in place of `make install`, so that no install script and no `.pnpmfile.cjs` runs in this job, even if the workspace later allows install scripts. This step runs on the machine that later holds the keys.
2. Download the artifact into an empty directory, and run `scripts/stage-release-binary.sh`, described below, to check the file and copy it to where `release-compile` wrote it, under `target/aarch64-apple-darwin/release/`.
3. Run `make release-bundle` with the environment's secrets and variables as `env` on this step, and with `SIGNING_IDENTITY` set from `APPLE_SIGNING_IDENTITY`.
4. Run `scripts/verify-release.sh --notarized target/aarch64-apple-darwin/release/bundle`, with `SIGNING_IDENTITY` set as in step 3.
5. Copy the DMG to `Switchboard.dmg`, so that the README's download link does not change from release to release.
6. Run `scripts/release-manifest.sh` to write `latest.json`.
7. Run `gh release create "$TAG" --draft --verify-tag --generate-notes` with the four files, with `GH_TOKEN` set on this step only.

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

The archive URL is `https://github.com/<slug>/releases/download/v<version>/Switchboard.app.tar.gz`, which starts working when the draft is published. Add `scripts/release-manifest.test.sh` and run it from `make test-scripts`. It checks that the output is valid JSON, that the platform key is present, and that the signature equals the file's content byte for byte.

**`RELEASING.md`** at the repository root, written as a how-to:

1. Run `make set-version VERSION=x.y.z`, open a pull request with the change, and merge it.
2. Wait for the `hygiene` workflow to pass on that commit on `main`. The release workflow checks this and does not run the tests again.
3. Tag the commit and push the tag: `git tag -a vx.y.z -m "Release vx.y.z"`, then `git push origin vx.y.z`.
4. When the `build` job has passed, GitHub asks you to approve the run for the `release` environment. Before you approve, check that the run's commit is the one you tagged, and read `git diff <previous tag> <new tag> -- .github/workflows Makefile scripts desktop/package.json desktop/src-tauri ':(exclude)desktop/src-tauri/src' ':(glob,icase)desktop/tauri*' Cargo.lock pnpm-lock.yaml rust-toolchain.toml pnpm-workspace.yaml .npmrc package.json`. Its paths under `desktop/` are `desktop/package.json`, everything under `desktop/src-tauri` except `desktop/src-tauri/src`, and each file directly in `desktop/` whose name starts with `tauri` in any letter case. rustup reads `rust-toolchain.toml` when the bundler runs Cargo, and pnpm reads `pnpm-workspace.yaml`, `.npmrc`, and the root `package.json` when the release job installs dependencies. Those files decide what runs in the job that holds the keys and which dependencies go into the build. For the first release, read the workflow, the `Makefile`, and the scripts in full.
5. Download the draft's update archive and signature with `gh release download`, and run `scripts/verify-update-signature.sh` on them.
6. Download `Switchboard.dmg` from the draft release in a browser, install it, and run the smoke test listed in the file: the app opens after one confirmation, a project loads, an agent answers a message, and Settings shows the new version.
7. Publish the draft.
8. In a copy of the previous release, confirm that the Update button appears and that the update installs.

The file also covers these cases:

- **A bad release.** Delete the release, and publish a fix under a higher version. An app that has downloaded the deleted release and not installed it discards it at its next check. An app that has installed it keeps it until the fix arrives, because apps only move to a greater version. The tag of a deleted release cannot be used again.
- **A lost update key.** Installed apps can never accept another update. Generate a new key, release with it, and ask users to download the DMG.
- **A leaked update key.** Replacing the GitHub secret does not stop installed apps from trusting the old key. An archive signed with it reaches an app only through a release on this repository, so first check the repository's releases and the GitHub account's sessions and tokens. Then generate a new key, publish one release that is signed with the old key and holds the new public key, and sign every later release with the new key. Verify that transition release with `scripts/verify-update-signature.sh --pubkey` and the old key's `.pub` file, because its overlay holds the new key. An app that never installs the transition release cannot verify a later release, so its user has to download the DMG.
- **A leaked certificate key.** Create a new certificate, replace the two certificate secrets, publish a release signed with it, and then revoke the old certificate in the Apple Developer account.
- **A leaked or lost app-specific password.** Revoke it in the Apple ID account, create a new one, and replace `APPLE_PASSWORD`.
- **Key storage.** Where each key and password is kept.

**`AGENTS.md`.** Name `scripts/stage-release-binary.test.sh` and `scripts/release-manifest.test.sh` in the description of `make test-scripts`.

### Definition of done

- `make check` passes, including the two new script tests.
- The maintainer merges a bump to a throwaway version such as `0.0.2` and pushes its tag. The `build` job passes without any secret. After approval the `release` job finishes, and a draft release holds `Switchboard.dmg`, `Switchboard.app.tar.gz`, `Switchboard.app.tar.gz.sig`, and `latest.json`. `scripts/verify-update-signature.sh` passes on the archive and signature downloaded from the draft. This run is also the check that `tauri bundle` works on a binary compiled in another job.
- The DMG, downloaded through a browser on a second macOS user account that has never run Switchboard, opens after one "downloaded from the internet" confirmation and shows no malware warning.
- A tag on a commit that is not on `main`, and a tag that does not match the workspace version, each fail the `build` job before it compiles.
- The draft release and its tag are deleted afterwards.

## Milestone 4. In-app updates

### Goal

A release build finds a newer release, downloads and verifies it, and shows the Update button. With no active work, a click installs the release and restarts the app. With active work, the button is disabled and says why. A source build does none of this and says so in Settings.

### Implementation

**Dependency and registration.** Add the plugin with `cargo add tauri-plugin-updater --package switchboard-app --target 'cfg(any(target_os = "macos", windows, target_os = "linux"))'`. In `setup`, register it only when the build's config has a `plugins.updater` entry (`app.config().plugins.0.contains_key("updater")`). A source build has no such entry, so it never registers the plugin, and its update state is `unavailable`.

**State.** Create `desktop/src-tauri/src/update.rs`, compiled for macOS only like the quit code it shares. It owns one update state for the app and emits an app-wide event on every change. The wire type is a `#[non_exhaustive]` enum tagged with `type`, in snake case, with a matching TypeScript union:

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

Put the plugin behind a small trait with three operations (check, download, install), so that the state machine is tested with a fake and never touches the network. The production implementation wraps `tauri_plugin_updater`.

**Checks.** A release build checks 15 seconds after launch, then every six hours, and when the user clicks "Check for updates" in Settings. Drive the schedule from an injected trigger, so that tests call the check directly and do not sleep. The rules:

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

The shared shutdown sets the value to shutting down as its first step, for Quit and for an update alike, and reads the lists of projects and agents to drain only after that step. An agent that is created or loaded during the shutdown is then either on the drain's list or unable to start a turn. Put the steps that need no `AppHandle` in one function, in this order: setting the value, shutting down agent access, reading the lists, cancelling forwards and workflow runs, the drain, and the release of the instance locks. The function takes `&AppState` and the agent-access handle as an `Option`, so that a test runs the shutdown without an `AppHandle`. Without that first step, a message sent from the window during Quit's drain reaches an agent whose slot was already dropped, creates a new actor, and starts a turn that nothing drains.

**Active-work check.** Add `Dispatcher::has_any_pending_work`, which asks every actor slot the dispatcher holds and counts a closing slot as work. `app_has_active_work` calls it in place of its loop over `agents_by_id`, so that the check also counts an agent that `begin_maintenance` has removed from that map while its project's folder is changed or its project is deleted. Quit uses the same function and gets the same correction. Move the function's body into a function of `&AppState`, so that tests reach it without an `AppHandle`.

**Commands.** Add `get_update_state`, `check_for_update`, and `install_update` as thin `#[tauri::command]` shims over `*_impl` functions, following `commands.rs`.

**Install and restart.** `install_update` is valid only in `ready`. Its `*_impl` function takes the active-work check as a parameter, so that tests script the check's answers. It runs these steps inside the command's own future, which Tauri runs to completion:

1. Call `QuitCoordinator::begin`. If it returns false, a quit is in progress, so return. From here until the install succeeds in step 6, hold a guard that, when dropped, does three things in this order. If the state is still `installing`, it returns the state to `ready` with an `install_error` that says the install did not finish. It sets work intake to open. It calls `coordinator.cancel()`.
2. Check for active work. If there is any, return an error that says work is active. Intake was never closed, so nothing was refused. The state stays `ready`.
3. Set work intake to updating.
4. Check for active work again. If there is any, return the same error.
5. Move to `installing`, and discard any check or download in flight.
6. Call the plugin's install with the held bytes through `tauri::async_runtime::spawn_blocking`, and await it with no timeout. On an error, return to `ready` with `install_error` set, or move to `reinstall_needed` if the error is `PreviousAppNotRestored`. On success, disarm the guard.
7. Call `coordinator.begin_shutdown()` and run the same orderly shutdown as Quit. Split `finish_orderly_quit` so that Quit and update share everything up to and including `approve_exit`, and differ only in the last call.
8. Call `app.request_restart()`.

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

**Update button.** Add `UpdateButton.svelte` under `desktop/src/lib/components/ui/`, built from the existing icon-button class and tooltip. Render it in two places:

- In the sidebar header in `ProjectsSidebar.svelte`, immediately to the left of the settings icon.
- In the title bar in `App.svelte`, whenever Settings is closed and the sidebar header is not showing. That includes the welcome screen with no projects, where no settings icon renders.

The button follows the state table. Its tooltips:

- Enabled: "Update to <version> and restart".
- Disabled for active work: "Version <version> is ready. Switchboard can update once no agent or workflow is running."
- After a failed install: the error, and the button stays clickable to try again.
- After the backend refuses a click for active work: the same text as the disabled state, and the button stays clickable.

For the disabled state, read whether any project is not idle from the activity observer that `workspace.svelte.ts` already runs, and export that one value from it. Do not add a second scan of the transcripts: the observer's pass is the app's most frequently re-run reactive code. The backend checks in steps 2 and 4 are the authority, because the window does not see work in a project it never loaded. When `install_update` returns the active-work error, show the active-work text and leave the button enabled, so that the next click asks the backend again. Only the window's own observation disables the button. A refusal must not disable it, because work that the window does not see can end without any event that would enable the button again.

Keep the update state in a small frontend store that calls `get_update_state` on start and listens for the change event. The event can arrive before the first call resolves, so the store must keep whichever is newer.

**Settings.** In the General section of `SettingsView.svelte`, add a row that shows the running version and the update state in words, with a "Check for updates" button and a "What's new" link to the release's page on GitHub when a version is known. In a source build the row shows the version and says that this copy was built from source and updates by pulling and rebuilding.

After a failed install, the row adds a sentence with the two likely causes: the app is not in the Applications folder, or the administrator password prompt was cancelled. In `reinstall_needed`, the row says that the installed copy may be damaged and that the user should download Switchboard again before quitting, with a link to the latest release.

**Seeing it in development.** A source build never reaches `ready`, so add a debug-only override: when `SWITCHBOARD_FAKE_UPDATE` is set to `ready` or `failed` in a debug build, the app uses the fake trait implementation. With `ready` the fake's install succeeds, and with `failed` it returns an error. Release-profile builds ignore the variable.

**Docs.** Add one sentence to the README: Switchboard requests the update manifest from GitHub shortly after it starts and every six hours, and sends nothing else.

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
  - It appears when a `ready` event arrives, including when the event arrives before `get_update_state` resolves.
  - It is disabled with the active-work tooltip while a project is not idle, and enabled when all are idle.
  - A click invokes `install_update`. The active-work error shows the active-work text and leaves the button enabled, and a second click invokes `install_update` again.
  - The busy state disables the button.
  - A failed install shows the error and stays clickable.
  - It renders in the title bar on the welcome screen with no projects.
- The Settings row renders each state, and its button invokes `check_for_update`.

### Definition of done

- `make check` passes.
- In `make dev` with `SWITCHBOARD_FAKE_UPDATE=ready`, the button shows to the left of the settings icon with the projects sidebar open, in the title bar with it collapsed, and on the welcome screen. With an agent mid-turn the button is disabled with its tooltip, and it becomes enabled when the turn ends.
- Run `make debug-app`, quit the instance that it opens, and open the app again with `open --env SWITCHBOARD_FAKE_UPDATE=ready "<path to the debug app>"`, so that the variable reaches a new process. A click with no active work shuts the app down and relaunches it. The relaunched process inherits the variable, so the button shows again.
- In the same app launched with `failed`, a click shows the error, a second click fails again, a message sent afterwards gets an answer, and Quit still quits.
- A source build installed by `make deploy` shows no button, makes no request to GitHub, and shows the built-from-source text in Settings.

## Milestone 5. First release and end-to-end check

### Goal

A private draft build updates itself to the first published release, `0.1.0`, with every permission intact. The README then points to that release.

### Implementation

The maintainer runs these steps, following `RELEASING.md` for each release. Throughout, quit Switchboard in one macOS account before opening it in the other, because both accounts' copies use one single-instance socket, and quit a copy before replacing its bundle.

1. **Build a private draft, `0.0.9`.** Do not publish it. Install it from the draft's DMG, and keep the DMG file. On a Mac that has run source builds, macOS asks for the Keychain password once on first launch, because an ad hoc build created the existing item. Click "Always Allow", and record that the prompt appeared.
2. **Use the draft build.** Store a credential by adding a prompt provider that rejects a request without it, and render one of that provider's prompts, for example by sending it to an agent. Turn on notifications and receive one, and use "Resume in terminal" once.
3. **Build `0.1.0` as a draft.** Its code differs from `0.0.9` only in the version, so that the updater people will depend on is the one this check exercises. Run the smoke test on its DMG in the second user account of step 5, with the app installed into that account's own `~/Applications` folder, so that the `0.0.9` app in `/Applications` stays installed. Confirm that the `0.0.9` app offers no update while `0.1.0` is a draft. No release is published yet, so the manifest URL returns 404: Settings shows a failed check, and no Update button appears.
4. **Publish `0.1.0`** and run the checks below in the `0.0.9` app. If a check fails, delete the `0.1.0` release at once, so that the `releases/latest` URLs stop serving it. The tag of a deleted release cannot be used again, so the fix is released as `0.1.1`.
5. **Repeat on a second macOS user account** that has never run a source build, so that its keychain holds no Switchboard item. In that account's `~/Applications` folder, replace the app with `0.0.9` from the saved DMG, add the same prompt provider with its credential, render one of its prompts, and update. This covers a Keychain item that a Developer ID build created.
6. **Finish.** Delete the `0.0.9` draft and its tag. Then merge the documentation changes below as their own pull request.

**README.** Rewrite the Install section so that it leads with the download link, says that the download is for Apple silicon Macs, lists the macOS versions the release was tested on, and describes the one-time confirmation on first open and how updates arrive. Say that Intel Macs have no download and that building from source on Intel is untested. Move the build-from-source steps under a heading for contributors, and remove the sentence about a planned Homebrew install.

**System design.** In section 10, change the macOS line to say that the app is a DMG download from GitHub Releases that updates itself.

### Definition of done

- After `0.1.0` is published, the `0.0.9` app's next check finds it, and the Update button appears once the download finishes.
- With an agent mid-turn, the button is disabled. When the turn ends, a click restarts the app into `0.1.0`. Settings shows `0.1.0`, and with no development build running, `pgrep -u "$USER" -x switchboard-app` prints exactly one process id.
- After the update, the app starts without a Keychain prompt. Rendering one of the provider's prompts, without entering the credential again, succeeds and raises no Keychain prompt. The provider rejects a request without the credential, so success shows that the new process read it from Keychain. A notification still arrives, and "Resume in terminal" raises no new permission prompt.
- An agent that answered a message before the update answers a new one after it, in the same session.
- `codesign -d -r-` prints the same designated requirement for both versions.
- Projects, agents, and conversations are unchanged after the update.
- On the second user account, rendering one of the provider's prompts after the update succeeds, and neither the update nor the rendering raises a Keychain prompt.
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
