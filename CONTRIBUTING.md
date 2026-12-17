# Contributing to Switchboard

Bug reports and feedback on the design are welcome as [GitHub issues](https://github.com/shane-kercheval/switchboard/issues). This page covers how to build Switchboard from source, which commands to run before you open a pull request, and where the code and the design documents are.

## Build from source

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

`make deploy` signs the app ad hoc, so macOS treats each build as a new app. If you use an MCP prompt server, Keychain asks for access again after every rebuild; choose **Always Allow**.

## Develop

Run every command from the repo root through `make`:

```sh
make dev     # run the app in development mode
make test    # Rust tests and the frontend's jsdom tests
make check   # format check, lint, tests, type-check, and the browser test suite
```

Run `make check` before you open a pull request. A change to `ios/` or `crates/remote-crypto` also needs `make check-ios`, which CI runs as a separate job.

[`AGENTS.md`](./AGENTS.md) lists every command and the coding and testing conventions, for people and AI agents alike.

## Repository layout

| Path                     | What it is                                                                     | Developer guide                                    |
| ------------------------ | ------------------------------------------------------------------------------ | -------------------------------------------------- |
| [`desktop/`](./desktop/) | The macOS app: Svelte frontend and Tauri shell                                 | [`desktop/README.md`](./desktop/README.md)         |
| [`ios/`](./ios/)         | The iPhone app (early scaffolding)                                             | [`ios/README.md`](./ios/README.md)                 |
| [`crates/`](./crates/)   | Shared Rust: agent CLI adapters, dispatcher, persistence, remote-access crypto | [`AGENTS.md`](./AGENTS.md)                         |
| [`docs/`](./docs/)       | Design, implementation plans, research                                         | [`docs/system-design.md`](./docs/system-design.md) |

## Design

[`docs/system-design.md`](./docs/system-design.md) describes what Switchboard is and the reasons for its design. [`docs/implementation_plans/`](./docs/implementation_plans/) holds the plan for each piece of work, past and current. To question a design decision, open an issue.

## Upgrading a source build from before September 2026

Two changes to stored data predate the first downloadable release, so they affect you only if you ran a build from source before September 2026.

### Projects stored in `.switchboard/` folders

Switchboard used to keep each project's state in a `.switchboard/` folder inside the working directory. It now keeps everything under `~/Library/Application Support/switchboard/`, so moving or deleting a checkout no longer takes its history with it.

Projects from before that change don't appear until you migrate them; the old folders are untouched until you do. Run this from a checkout **before** using the new version, because the first time the new version saves its settings it drops the directory list the tool reads:

```
cargo run -p switchboard-migrate
```

It copies each directory's projects into the new location and prints a report. It never modifies or deletes the originals, so if the result looks wrong, delete the new store and run it again. Unavailable directories (a deleted worktree, an unplugged disk) are reported and skipped.

### Prompt server credentials

Switchboard keeps all MCP prompt-provider credentials in one Keychain item. Upgrading from the older per-provider format means signing in to OAuth providers again and re-adding bearer providers; the old per-provider Keychain entries can then be deleted.
