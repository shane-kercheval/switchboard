.PHONY: dev build open run install-app uninstall-app debug-app uninstall-debug-app deploy test test-browser lint fmt check check-rust check-frontend check-frontend-no-browser clean clean-stale install ios-crypto check-ios test-live test-live-claude test-live-codex test-live-antigravity cli-surface test-scripts set-version release-compile release-bundle release-build

# Crates that carry live (`#[ignore]`-gated) harness tests.
LIVE_PKGS := -p switchboard-harness -p switchboard-dispatcher -p switchboard-app

# Fetch frontend (JS/TS) dependencies into node_modules. This installs the
# project's *dependencies*, not the app — to install the built app into
# /Applications, see `install-app` / `deploy`. Neither command receives a
# signing credential (WITHOUT_SIGNING_SECRETS, below).
install:
	@$(WITHOUT_SIGNING_SECRETS) node -e 'const m=Number(process.versions.node.split(".")[0]); if(m<22){console.error("Switchboard needs Node >= 22 (you have "+process.versions.node+"). Switch Node versions and retry.");process.exit(1)}'
	$(WITHOUT_SIGNING_SECRETS) pnpm install --frozen-lockfile
	@touch $(PNPM_STAMP)

# Targets that run the frontend depend on this stamp rather than on `install`,
# so they reinstall the pnpm workspace only when a manifest or the lockfile is
# newer than the last install: current after a pull (including CONTRIBUTING.md's
# `git pull && make deploy`), free otherwise. `clean` removes it with
# node_modules.
PNPM_STAMP := node_modules/.install-stamp
$(PNPM_STAMP): package.json desktop/package.json pnpm-workspace.yaml pnpm-lock.yaml
	@$(MAKE) --no-print-directory install

# Incremental compilation is off for the whole-workspace targets below.
# It exists to speed up rebuilding one changed crate; for a target that builds
# everything it buys nothing and costs a great deal of disk (it grew to 26 GB
# here before the 2026-08-25 cleanup). `make dev` deliberately does NOT set
# this — the edit-rebuild loop is exactly the case incremental is for.
NO_INCR := CARGO_INCREMENTAL=0

# The desktop frontend is the `desktop/` package of the pnpm workspace rooted
# here; its scripts (and the Tauri CLI, which finds `desktop/src-tauri`) run
# from that directory. Formatting stays at the root, where it covers the root
# Markdown too.
DESKTOP := pnpm --dir desktop

DEFAULT_DEV_PORT := 1420
DEV_PORT ?= $(DEFAULT_DEV_PORT)

# Per-instance global config dir, keyed on DEV_PORT (the same value that keeps
# the Vite/Tauri dev servers from colliding). The default port resolves to the
# bare `switchboard-dev` — identical to the in-binary fallback a non-`make dev`
# launch (`cargo run`, IDE run button) uses — so alternating launch methods
# doesn't silently swap dev registries. Only additional instances on other
# ports get a `-<port>` suffix, so two simultaneous dev builds don't share one
# `workspace.yaml`. Read only by debug builds (see `workspace_config_path` in
# desktop/src-tauri/src/lib.rs). macOS path; v1 is macOS-only.
DEV_SUFFIX := $(if $(filter-out $(DEFAULT_DEV_PORT),$(DEV_PORT)),-$(DEV_PORT))
DEV_CONFIG_DIR := $(HOME)/Library/Application Support/switchboard-dev$(DEV_SUFFIX)

dev: $(PNPM_STAMP)
	SWITCHBOARD_CONFIG_DIR="$(DEV_CONFIG_DIR)" VITE_DEV_PORT=$(DEV_PORT) VITE_GIT_BRANCH=$(shell git branch --show-current) $(DESKTOP) tauri dev --config '{"build":{"devUrl":"http://localhost:$(DEV_PORT)"}}'

# Variables the Tauri bundler reads from the environment. The certificate pair
# makes it import that certificate and refuse any other identity, and either
# set of notarization credentials makes it notarize every signed app, ad hoc
# ones included.
APPLE_CERT_AND_NOTARY_VARS := APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID APPLE_API_KEY APPLE_API_ISSUER APPLE_API_KEY_PATH

# Every variable that holds or locates a signing or notarization credential,
# including the names older Tauri versions read. Only the bundle step needs
# them, so dependency installs, the key check, and the release compile run
# without them, and without MAKEFLAGS and MFLAGS, which carry every variable
# given on the make command line.
SIGNING_SECRETS := $(APPLE_CERT_AND_NOTARY_VARS) TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD TAURI_SIGNING_PRIVATE_KEY_PATH TAURI_PRIVATE_KEY TAURI_PRIVATE_KEY_PASSWORD TAURI_PRIVATE_KEY_PATH
WITHOUT_SIGNING_SECRETS := env $(foreach v,$(SIGNING_SECRETS) MAKEFLAGS MFLAGS,-u $(v))

# A source build is never notarized. `build` signs with the certificate that a
# non-blank SIGNING_IDENTITY names, and otherwise ad hoc like `debug-app`. The
# bundler prefers APPLE_SIGNING_IDENTITY to the config's signingIdentity, so it
# is set from SIGNING_IDENTITY or removed.
AD_HOC_BUILD_ENV := env $(foreach v,$(APPLE_CERT_AND_NOTARY_VARS) APPLE_SIGNING_IDENTITY,-u $(v))
BUILD_ENV = $(if $(strip $(SIGNING_IDENTITY)),env $(foreach v,$(APPLE_CERT_AND_NOTARY_VARS),-u $(v)) APPLE_SIGNING_IDENTITY="$$SIGNING_IDENTITY",$(AD_HOC_BUILD_ENV))

# Release build of the macOS .app bundle (the only artifact that carries the
# bundled icon). `--bundles app` skips the .dmg packaging step. Output:
# target/release/bundle/macos/Switchboard.app
#
# It signs ad hoc, so macOS treats each build as a new app and Keychain asks
# again after every rebuild. A certificate keeps that approval from one build to
# the next, because the designated requirement then names the team instead of
# the build's hash:
#
#   make deploy SIGNING_IDENTITY="Developer ID Application: <name> (<team id>)"
build: $(PNPM_STAMP)
	$(BUILD_ENV) $(DESKTOP) tauri build --bundles app
	# Guards a *runtime* precondition, not a distribution one: UNUserNotificationCenter
	# silently refuses to deliver from a bundle without a real signature, so losing
	# the ad-hoc signingIdentity would ship an app whose notifications just stop with
	# no error anywhere. Failing the build is the only place that regression is loud.
	codesign --verify --deep --strict target/release/bundle/macos/Switchboard.app

open:
	open target/release/bundle/macos/Switchboard.app

run: build open

# Install the *built* app into /Applications (distinct from `install`, which
# fetches dependencies). Copies an already-built bundle — run `build` first, or
# use `deploy` for build + install + launch in one step. Remove any prior bundle
# first so stale files from an older build don't linger inside the installed
# .app (a plain `cp` merges into the existing one).
install-app:
	rm -rf /Applications/Switchboard.app
	cp -R target/release/bundle/macos/Switchboard.app /Applications/

uninstall-app:
	rm -rf /Applications/Switchboard.app

# Debug build, installed and launched as a real app — the only way to exercise OS
# notifications. `UNUserNotificationCenter` refuses to deliver unless the process
# runs from a code-signed bundle installed under an Applications directory and
# registered with Launch Services; a bundle sitting in `target/` fails even when
# its signature is valid, and `make dev` (a bare binary) fails outright. Installs
# under a separate name so the real /Applications/Switchboard.app keeps its own
# notification authorization and is not replaced. Remove with `uninstall-debug-app`.
# Both are overridable on the command line. The identifier override is
# load-bearing, not cosmetic: macOS keys notification authorization on the bundle
# identifier, so without it the debug build would inherit — and could revoke —
# the installed app's permission.
#
# A *fresh* identifier is also the only reliable way to see the notification
# permission prompt again; macOS asks once per identifier and never re-asks. To
# capture the prompt for documentation, pair a throwaway identifier with the real
# display name so the dialog reads "Switchboard":
#
#   make debug-app DEBUG_APP_NAME=Switchboard DEBUG_APP_ID=com.switchboard.desktop.shot
#   make uninstall-debug-app DEBUG_APP_NAME=Switchboard
DEBUG_APP_NAME ?= Switchboard (debug)
DEBUG_APP_ID ?= com.switchboard.desktop.debug
DEBUG_APP := $(HOME)/Applications/$(DEBUG_APP_NAME).app
DEBUG_APP_CONFIG := {"productName":"$(DEBUG_APP_NAME)","identifier":"$(DEBUG_APP_ID)"}

debug-app: $(PNPM_STAMP)
	$(AD_HOC_BUILD_ENV) $(DESKTOP) tauri build --debug --bundles app --config '$(DEBUG_APP_CONFIG)'
	codesign --verify --deep --strict "target/debug/bundle/macos/$(DEBUG_APP_NAME).app"
	rm -rf "$(DEBUG_APP)"
	mkdir -p "$(HOME)/Applications"
	cp -R "target/debug/bundle/macos/$(DEBUG_APP_NAME).app" "$(DEBUG_APP)"
	/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$(DEBUG_APP)"
	open "$(DEBUG_APP)"

uninstall-debug-app:
	rm -rf "$(DEBUG_APP)"

deploy: build install-app
	open /Applications/Switchboard.app

# Release builds: Apple silicon, signed with a Developer ID, and able to update
# themselves. Compiling and bundling are separate targets so that the release
# workflow can compile on a machine that holds no secret and bundle on one that
# holds the keys. Outputs go under target/aarch64-apple-darwin/release/bundle/,
# so they never replace target/release/bundle/macos/, which install-app copies.
RELEASE_TARGET := aarch64-apple-darwin
RELEASE_BUNDLE_DIR := target/$(RELEASE_TARGET)/release/bundle
RELEASE_ARCHIVE := $(RELEASE_BUNDLE_DIR)/macos/Switchboard.app.tar.gz
# Only the release targets pass this overlay, so it is what makes a build a
# release build. Absolute, because the CLI reads a relative path from desktop/.
RELEASE_CONFIG := $(CURDIR)/desktop/src-tauri/tauri.release.conf.json
# The Tauri CLI's own entry script, run with Node from desktop/. release-bundle
# does not run pnpm, because pnpm runs a repository's .pnpmfile.cjs on every
# command, exec included, and the bundle step holds the keys. The recipe expands
# TAURI_CLI unquoted, so the path is relative: the shell would split an absolute
# path where the checkout's path holds a space.
TAURI_CLI := node ./node_modules/@tauri-apps/cli/tauri.js
# Notarization uses the Apple ID route only.
NOTARIZATION_VARS := APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID
NOTARIZATION_SET := [ -n "$${APPLE_ID:-}" ] && [ -n "$${APPLE_PASSWORD:-}" ] && [ -n "$${APPLE_TEAM_ID:-}" ]

# The three notarization variables must be all set or all empty: with only some
# of them, the build would skip notarization and still pass its checks.
define require_bundle_inputs
@case "$${SIGNING_IDENTITY:-}" in *[![:space:]]*) ;; *) echo "Set SIGNING_IDENTITY to the certificate's name: 'Developer ID Application: <name> (<team id>)'" >&2; exit 1 ;; esac
@test -n "$${TAURI_SIGNING_PRIVATE_KEY:-}" || { echo "Set TAURI_SIGNING_PRIVATE_KEY to the content of the update key's private half" >&2; exit 1; }
@set=; missing=; for v in $(NOTARIZATION_VARS); do eval "value=\$${$$v:-}"; if [ -n "$$value" ]; then set=1; else missing="$$missing $$v"; fi; done; \
	if [ -n "$$set" ] && [ -n "$$missing" ]; then echo "Notarizing needs APPLE_ID, APPLE_PASSWORD, and APPLE_TEAM_ID together. Missing:$$missing" >&2; exit 1; fi
endef

# The overlay applies here too, because the updater configuration is compiled
# into the binary. Signs nothing and never reads SIGNING_IDENTITY.
release-compile: $(PNPM_STAMP)
	$(WITHOUT_SIGNING_SECRETS) scripts/updater-pubkey.sh "$(RELEASE_CONFIG)" >/dev/null
	$(WITHOUT_SIGNING_SECRETS) $(NO_INCR) \
		$(DESKTOP) tauri build --no-bundle --target $(RELEASE_TARGET) --config "$(RELEASE_CONFIG)" -- --locked

# Expects the binary that release-compile built from the same commit, version,
# and overlay, and does not check it: the bundler takes the version and the
# update key from the checkout. Starts no pnpm install, because the release
# workflow decides how dependencies are installed.
#
# A bundle hook would run on the machine that holds the keys, so the hook check
# requires tauri.conf.json and allows only the two config files, and
# TAURI_APP_PATH stops Tauri from finding a config directory other than
# desktop/src-tauri. The CLI runs from desktop/, as the package's scripts do.
# TAURI_CLI_VERBOSITY=0 overrides -v, and RUST_LOG is removed, because the CLI's
# debug log prints the certificate password. CI=true makes the bundler skip, by
# default, the AppleScript that arranges the DMG window in Finder, as it does in
# GitHub Actions, so the build needs no permission to control Finder. With the
# three notarization variables set, Tauri notarizes and staples the app, and
# this target does the same for the DMG; otherwise none of them reaches Tauri,
# and neither do the App Store Connect API variables in any case. When Apple
# does not accept the DMG, the target prints Apple's log, as Tauri does for the
# app, so that the reason shows in the build's own output. It staples only when
# notarytool also exits with status 0.
release-bundle:
	$(require_bundle_inputs)
	scripts/updater-pubkey.sh "$(RELEASE_CONFIG)" >/dev/null
	scripts/check-bundle-hooks.sh desktop/src-tauri "$(RELEASE_CONFIG)"
	if $(NOTARIZATION_SET); then sign_only=; else sign_only="$(foreach v,$(NOTARIZATION_VARS),-u $(v))"; fi; \
	cd desktop && env $$sign_only -u APPLE_API_KEY -u APPLE_API_ISSUER -u APPLE_API_KEY_PATH -u RUST_LOG \
		CI=true TAURI_CLI_VERBOSITY=0 TAURI_APP_PATH="$(CURDIR)/desktop/src-tauri" APPLE_SIGNING_IDENTITY="$$SIGNING_IDENTITY" \
		$(TAURI_CLI) bundle --target $(RELEASE_TARGET) --bundles app,dmg --config "$(RELEASE_CONFIG)"
	if $(NOTARIZATION_SET); then \
		dmg="$(RELEASE_BUNDLE_DIR)/dmg/Switchboard_$$(scripts/workspace-version.sh)_aarch64.dmg"; \
		submit_status=0; \
		submission=$$(xcrun notarytool submit "$$dmg" --apple-id "$$APPLE_ID" --password "$$APPLE_PASSWORD" --team-id "$$APPLE_TEAM_ID" --wait --output-format json) || submit_status=$$?; \
		id=$$(printf '%s' "$$submission" | /usr/bin/plutil -extract id raw -o - - 2>/dev/null) || id=; \
		result=$$(printf '%s' "$$submission" | /usr/bin/plutil -extract status raw -o - - 2>/dev/null) || result=; \
		if [ "$$submit_status" -ne 0 ] || [ "$$result" != Accepted ]; then \
			if [ "$$submit_status" -ne 0 ]; then \
				echo "FAIL xcrun notarytool submit exited with status $$submit_status$${id:+ for submission $$id}$${result:+, whose status is $$result}" >&2; \
			else \
				echo "FAIL Apple did not accept the DMG$${id:+ (submission $$id)}: $${result:-no status}" >&2; \
			fi; \
			printf '%s\n' "$$submission" >&2; \
			if [ -n "$$id" ]; then \
				echo "Apple's notarization log for the DMG:" >&2; \
				xcrun notarytool log "$$id" --apple-id "$$APPLE_ID" --password "$$APPLE_PASSWORD" --team-id "$$APPLE_TEAM_ID" >&2 || true; \
			fi; \
			exit 1; \
		fi; \
		echo "ok   Apple accepted the DMG (submission $$id)"; \
		xcrun stapler staple "$$dmg"; \
	fi

release-build:
	$(require_bundle_inputs)
	$(MAKE) --no-print-directory release-compile
	$(MAKE) --no-print-directory release-bundle
	notarized=; if $(NOTARIZATION_SET); then notarized=--notarized; fi; \
		scripts/verify-release.sh $$notarized $(RELEASE_BUNDLE_DIR)
	scripts/verify-update-signature.sh $(RELEASE_ARCHIVE) $(RELEASE_ARCHIVE).sig

test: $(PNPM_STAMP)
	$(NO_INCR) cargo test --workspace --all-features --locked
	$(DESKTOP) test

# Real-WebKit frontend tests (Vitest browser mode) for the layout-coupled slice
# jsdom can't see. Kept out of `test` so the fast jsdom inner loop stays offline
# and quick. Ensures the WebKit binary first (idempotent, near-instant when
# already present) so this target — and `check`, which runs it — is
# self-sufficient on a checkout that never ran `playwright install` by hand.
test-browser: $(PNPM_STAMP)
	$(DESKTOP) exec playwright install webkit
	$(DESKTOP) test:browser

lint: $(PNPM_STAMP)
	cargo fmt --all -- --check
	$(NO_INCR) cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
	$(DESKTOP) lint
	$(DESKTOP) check
	pnpm format:check

fmt:
	cargo fmt --all
	pnpm format

check-rust:
	cargo fmt --all -- --check
	$(NO_INCR) cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
	$(NO_INCR) cargo test --workspace --all-features --locked

# The frontend checks that need no Mac: CI runs this target on Linux, so keep
# anything macOS-only out of it.
check-frontend-no-browser:
	pnpm install --frozen-lockfile
	$(DESKTOP) lint
	$(DESKTOP) check
	pnpm format:check
	$(DESKTOP) test

check-frontend: check-frontend-no-browser test-browser

check: check-rust check-frontend test-scripts

# The iOS app (`ios/`) links `crates/remote-crypto` as an
# xcframework with UniFFI-generated Swift bindings. Both are build products,
# written into the package's gitignored `Generated/` directory; run
# `ios-crypto` once before opening the project in Xcode, and again after
# changing the crate.
IOS_PROJECT := ios/SwitchboardMobile.xcodeproj
IOS_KIT := ios/SwitchboardMobileKit
IOS_GENERATED := $(IOS_KIT)/Generated
IOS_STAGING := target/ios-crypto
IOS_DERIVED_DATA := target/ios-derived-data
IOS_CRYPTO_LIB := libswitchboard_remote_crypto.a
IOS_CRYPTO_FFI := switchboard_remote_cryptoFFI
IOS_RUST_TARGETS := aarch64-apple-ios aarch64-apple-ios-sim
UNIFFI_BINDGEN := tools/uniffi-bindgen/Cargo.toml

# The newest available iPhone simulator, unless overridden with
# `IOS_SIMULATOR_ID=<udid>`. Resolved lazily, so only `check-ios` pays for it.
IOS_SIMULATOR_ID ?= $(shell xcrun simctl list devices available | grep -E '^ +iPhone' | tail -1 | grep -oE '[0-9A-F]{8}(-[0-9A-F]{4}){3}-[0-9A-F]{12}')
IOS_DESTINATION = platform=iOS Simulator,id=$(IOS_SIMULATOR_ID)

# Everything is generated into the staging directory and moved into
# `Generated/` only once every output exists, so a failed run leaves the last
# working package in place.
ios-crypto:
	@lock_version() { awk '/^name = "uniffi"$$/ { getline; print $$3 }' "$$1"; }; \
	crate=$$(lock_version Cargo.lock); tool=$$(lock_version tools/uniffi-bindgen/Cargo.lock); \
	[ -n "$$crate" ] && [ "$$crate" = "$$tool" ] || { \
		echo "uniffi differs: crates/remote-crypto has $$crate, tools/uniffi-bindgen has $$tool. Pin the tool to the crate's version."; exit 1; }
	for target in $(IOS_RUST_TARGETS); do \
		$(NO_INCR) cargo rustc -p switchboard-remote-crypto --lib --profile ios --locked --target $$target --crate-type staticlib || exit 1; \
	done
	rm -rf $(IOS_STAGING)
	$(NO_INCR) cargo run -q --manifest-path $(UNIFFI_BINDGEN) --target-dir target --locked -- \
		generate --library target/aarch64-apple-ios/ios/$(IOS_CRYPTO_LIB) --language swift --out-dir $(IOS_STAGING)/bindings
	# Each xcframework's headers sit in a directory named for their module, so a
	# second Rust xcframework can never collide on `module.modulemap`.
	mkdir -p $(IOS_STAGING)/headers/$(IOS_CRYPTO_FFI) $(IOS_STAGING)/Generated/SwitchboardRemoteCrypto
	cp $(IOS_STAGING)/bindings/$(IOS_CRYPTO_FFI).h $(IOS_STAGING)/headers/$(IOS_CRYPTO_FFI)/
	cp $(IOS_STAGING)/bindings/$(IOS_CRYPTO_FFI).modulemap $(IOS_STAGING)/headers/$(IOS_CRYPTO_FFI)/module.modulemap
	cp $(IOS_STAGING)/bindings/switchboard_remote_crypto.swift $(IOS_STAGING)/Generated/SwitchboardRemoteCrypto/
	xcodebuild -create-xcframework \
		-library target/aarch64-apple-ios/ios/$(IOS_CRYPTO_LIB) -headers $(IOS_STAGING)/headers \
		-library target/aarch64-apple-ios-sim/ios/$(IOS_CRYPTO_LIB) -headers $(IOS_STAGING)/headers \
		-output $(IOS_STAGING)/Generated/SwitchboardRemoteCryptoFFI.xcframework
	test -s $(IOS_STAGING)/Generated/SwitchboardRemoteCrypto/switchboard_remote_crypto.swift
	test -f $(IOS_STAGING)/Generated/SwitchboardRemoteCryptoFFI.xcframework/Info.plist
	rm -rf $(IOS_GENERATED)
	mv $(IOS_STAGING)/Generated $(IOS_GENERATED)

# Before the slow Rust build, checks that only Crypto/ (and, among the tests,
# MacHalves.swift) imports the generated bindings, that nothing outside the
# tests names the Mac's test-only handshake halves, and that a simulator
# exists. Then builds the app and runs the package's tests on a simulator,
# builds Release, and checks both built Info.plists. A separate CI job, so
# `check` (and its wall time) is unchanged; `check` is therefore no longer
# everything CI runs.
check-ios:
	ios/scripts/check-binding-imports.sh
	ios/scripts/check-test-only-calls.sh
	@test -n "$(IOS_SIMULATOR_ID)" || { echo "No available iPhone simulator. Install one in Xcode, or pass IOS_SIMULATOR_ID=<udid>."; exit 1; }
	$(MAKE) ios-crypto
	xcodebuild test -quiet -project $(IOS_PROJECT) -scheme SwitchboardMobile -configuration Debug \
		-destination '$(IOS_DESTINATION)' -derivedDataPath $(IOS_DERIVED_DATA) CODE_SIGNING_ALLOWED=NO
	xcodebuild build -quiet -project $(IOS_PROJECT) -scheme SwitchboardMobile -configuration Release \
		-destination '$(IOS_DESTINATION)' -derivedDataPath $(IOS_DERIVED_DATA) CODE_SIGNING_ALLOWED=NO
	ios/scripts/check-info-plist.sh $(IOS_DERIVED_DATA)/Build/Products/Debug-iphonesimulator/SwitchboardMobile.app/Info.plist Debug
	ios/scripts/check-info-plist.sh $(IOS_DERIVED_DATA)/Build/Products/Release-iphonesimulator/SwitchboardMobile.app/Info.plist Release

# `--no-fail-fast` runs every test binary even after one fails, so a single
# failure cannot hide the results of the binaries after it; cargo still exits
# non-zero when any test fails.
test-live:
	cargo test --locked --no-fail-fast $(LIVE_PKGS) -- --ignored

# Per-harness live tests, to spend subscription quota on only the harness you
# care about (e.g. after a CLI version bump). Each filters by the harness name,
# which every live test for that harness carries (see the naming convention in
# AGENTS.md). Preview without spending quota by appending `--list` to the
# underlying cargo command.
test-live-claude:
	cargo test --locked --no-fail-fast $(LIVE_PKGS) claude -- --ignored

test-live-codex:
	cargo test --locked --no-fail-fast $(LIVE_PKGS) codex -- --ignored

test-live-antigravity:
	cargo test --locked --no-fail-fast $(LIVE_PKGS) antigravity -- --ignored

# Snapshot a harness CLI's command surface (every command and subcommand's
# help, plus its slash commands or app-server methods) for a harness update
# review to `git diff`. HARNESS is codex, claude or agy. See
# docs/harness-update-review.md for when to regenerate it.
# CLI_SURFACE_DIR is overridable so scripts/cli-surface.test.sh can exercise
# this target without touching the committed snapshots.
CLI_SURFACE_DIR ?= docs/research/cli-surface
cli-surface:
	@test -n "$(HARNESS)" || { echo "usage: make cli-surface HARNESS=codex|claude|agy" >&2; exit 2; }
	scripts/cli-surface.sh $(HARNESS) > $(CLI_SURFACE_DIR)/$(HARNESS).txt.tmp || { rm -f $(CLI_SURFACE_DIR)/$(HARNESS).txt.tmp; exit 1; }
	mv $(CLI_SURFACE_DIR)/$(HARNESS).txt.tmp $(CLI_SURFACE_DIR)/$(HARNESS).txt

# Sets the app's version, which is written only in the `version` line of the
# root Cargo.toml's [workspace.package] table, then brings Cargo.lock in line
# because CI builds with --locked. The version becomes the bundle's
# CFBundleShortVersionString, which allows only three integers, so a suffix
# such as -rc.1 is refused. awk reads VERSION through ENVIRON, because -v would
# decode backslash escapes before the check. If Cargo fails, both files go back
# to what they were.
set-version:
	@awk 'BEGIN { exit !(ENVIRON["VERSION"] ~ /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$$/) }' || { \
		echo "usage: make set-version VERSION=x.y.z, three integers with no leading zeros and no suffix" >&2; exit 2; }
	@test -f Cargo.lock || { echo "Cargo.lock is missing; set-version updates the committed lockfile" >&2; exit 1; }
	awk ' \
		/^\[/ { in_table = ($$0 == "[workspace.package]") } \
		in_table && !done && /^version[ \t]*=/ { print "version = \"" ENVIRON["VERSION"] "\""; done = 1; next } \
		{ print } \
		END { exit !done }' Cargo.toml > Cargo.toml.tmp || { \
		rm -f Cargo.toml.tmp; echo "no version line in [workspace.package] of Cargo.toml" >&2; exit 1; }
	@backup=$$(mktemp -d "$${TMPDIR:-/tmp}/set-version.XXXXXX") && cp Cargo.toml Cargo.lock "$$backup/" || { \
		rm -rf "$$backup" Cargo.toml.tmp; echo "cannot back up Cargo.toml and Cargo.lock, so nothing changed" >&2; exit 1; }; \
	if mv Cargo.toml.tmp Cargo.toml && cargo update --workspace; then \
		rm -rf "$$backup"; \
	elif cp "$$backup/Cargo.toml" "$$backup/Cargo.lock" . && rm -rf "$$backup" Cargo.toml.tmp; then \
		echo "set-version failed, so Cargo.toml and Cargo.lock are as they were" >&2; exit 1; \
	else \
		echo "set-version failed, and restoring Cargo.toml and Cargo.lock from $$backup failed too" >&2; exit 1; \
	fi

# Tests for the repo's scripts and their Makefile targets on throwaway inputs:
# fake CLIs, a one-crate Cargo workspace, made-up keys, small programs and app
# bundles signed ad hoc, and local git repositories. Needs no harness, login,
# certificate, or network. Part of `check` and CI.
test-scripts:
	bash scripts/cli-surface.test.sh
	bash scripts/set-version.test.sh
	bash scripts/check-bundle-hooks.test.sh
	bash scripts/updater-pubkey.test.sh
	bash scripts/verify-update-signature.test.sh
	bash scripts/verify-release.test.sh
	bash scripts/release-env.test.sh
	bash scripts/stage-release-binary.test.sh
	bash scripts/release-manifest.test.sh
	bash scripts/check-release-request.test.sh
	bash scripts/publish-release.test.sh
	bash scripts/check-latest-release.test.sh
	bash scripts/check-launch.test.sh
	bash scripts/setup-release-environment.test.sh

# Delete build artifacts nothing has touched in a week, WITHOUT throwing away
# the warm cache (unlike `clean`, which forces a full rebuild).
#
# Cargo never garbage-collects `target/` — it accumulates one set of artifacts
# per crate/feature/target-kind combination, forever. Left alone it reached
# 1,003,147 files / 249 GB here, at which point a no-op `cargo check` on the
# smallest crate took 7.2s and `make check` stopped finishing at all: the cost
# is a filesystem scan paid up front by every cargo invocation, before any
# compilation. Run this when builds start feeling slow; it is safe at any time
# (everything it deletes is regenerated from source).
clean-stale:
	@command -v cargo-sweep >/dev/null 2>&1 || { \
		echo "cargo-sweep not installed. Run: cargo install cargo-sweep"; exit 1; }
	@echo "target/ before: $$(du -sh target 2>/dev/null | cut -f1)"
	cargo sweep --time 7
	@echo "target/ after:  $$(du -sh target 2>/dev/null | cut -f1)"

clean:
	cargo clean
	rm -rf node_modules dist desktop/node_modules desktop/dist
