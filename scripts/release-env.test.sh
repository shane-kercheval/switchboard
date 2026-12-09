#!/usr/bin/env bash
# Tests which variables reach each command that `make release-compile`,
# `release-bundle`, `build`, and `debug-app` run. Fake pnpm, node, plutil,
# codesign, and xcrun first on PATH, and a fake Tauri CLI given as TAURI_CLI,
# record their arguments, directory, and environment and build nothing, and
# every credential here is a made-up value. `debug-app` is
# only printed with `make -n`, and its build command is run alone, because the
# target installs and opens the app.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd -P)
version=$("$repo/scripts/workspace-version.sh")
config="$repo/desktop/src-tauri/tauri.release.conf.json"
dmg="target/aarch64-apple-darwin/release/bundle/dmg/Switchboard_${version}_aarch64.dmg"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failures=0
marker=command-line-marker-5c2e
identity="Developer ID Application: Test Person (ABCDE12345)"
apple_vars=(APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID APPLE_API_KEY APPLE_API_ISSUER APPLE_API_KEY_PATH)
secrets=("${apple_vars[@]}" TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD TAURI_SIGNING_PRIVATE_KEY_PATH
  TAURI_PRIVATE_KEY TAURI_PRIVATE_KEY_PASSWORD TAURI_PRIVATE_KEY_PATH)

# The caller's values never reach the targets under test.
unset "${secrets[@]}" APPLE_SIGNING_IDENTITY SIGNING_IDENTITY RUST_LOG CI TAURI_CLI_VERBOSITY TAURI_APP_PATH CARGO_INCREMENTAL

# Each call writes one file: its arguments, whether each credential variable is
# set (never its value), the values of the variables that are not credentials,
# and whether MAKEFLAGS or MFLAGS carries the variable given on the command line.
mkdir "$tmp/bin" "$tmp/node-bin"
cat >"$tmp/recorder" <<'EOF'
#!/usr/bin/env bash
n=$(($(cat "$RECORD_COUNT" 2>/dev/null || echo 0) + 1))
echo "$n" >"$RECORD_COUNT"
tool=$(basename "$0")
{
  printf 'args'
  printf ' %s' "$@"
  printf '\n'
  echo "cwd $PWD"
  for v in $RECORD_PRESENCE; do
    if [[ -n ${!v+x} ]]; then echo "set $v"; else echo "unset $v"; fi
  done
  for v in $RECORD_VALUES; do
    if [[ -n ${!v+x} ]]; then echo "value $v=${!v}"; else echo "unset $v"; fi
  done
  case "${MAKEFLAGS:-} ${MFLAGS:-}" in *"$RECORD_MARKER"*) echo "makeflags carry the marker" ;; esac
} >"$RECORD_DIR/$(printf %03d "$n")-$tool"
if [[ $tool == plutil ]]; then exec /usr/bin/plutil "$@"; fi
# notarytool answers with the JSON, the exit status, and the log that the test chose.
if [[ $tool == xcrun && ${1:-} == notarytool && ${2:-} == submit ]]; then
  printf '%s\n' "$FAKE_NOTARY_SUBMISSION"
  exit "${FAKE_NOTARY_EXIT:-0}"
fi
if [[ $tool == xcrun && ${1:-} == notarytool && ${2:-} == log ]]; then printf '%s\n' "$FAKE_NOTARY_LOG"; fi
EOF
chmod +x "$tmp/recorder"
for tool in pnpm plutil codesign xcrun tauri; do cp "$tmp/recorder" "$tmp/bin/$tool"; done
cp "$tmp/recorder" "$tmp/node-bin/node"
export RECORD_DIR="$tmp/calls" RECORD_COUNT="$tmp/count" RECORD_MARKER=$marker
accepted='{"id":"2b7c1e40-0000-4000-8000-000000000001","status":"Accepted","message":"Processing complete"}'
rejected='{"id":"2b7c1e40-0000-4000-8000-000000000002","status":"Invalid","message":"Processing complete"}'
export FAKE_NOTARY_SUBMISSION=$accepted FAKE_NOTARY_LOG='{"issues":[{"message":"fake notarization issue"}]}'
export RECORD_PRESENCE="${secrets[*]} RUST_LOG"
export RECORD_VALUES="APPLE_SIGNING_IDENTITY TAURI_APP_PATH TAURI_CLI_VERBOSITY CI CARGO_INCREMENTAL"

exported=()
for v in "${secrets[@]}"; do exported+=("$v=exported-value"); done

problems=()
problem() { problems+=("$1"); }
pass() { echo "ok   $1"; }
finish() {
  if ((${#problems[@]} == 0)); then
    pass "$1"
  else
    echo "FAIL $1"
    printf '     - %s\n' "${problems[@]}"
    sed 's/^/     | /' "$tmp/out"
    failures=$((failures + 1))
  fi
  problems=()
}

# run_make <PATH prefix> [VAR=value...] -- <make arguments...>
# Runs make in the repo, or in run_dir when it is set, with only the given variables added to the environment,
# a stamp file in place of node_modules/.install-stamp, and a fresh record. Sets status.
run_make() {
  local path=$1 vars=()
  shift
  while [[ $1 != -- ]]; do
    vars+=("$1")
    shift
  done
  shift
  rm -rf "$tmp/calls" "$tmp/count"
  mkdir "$tmp/calls"
  status=0
  env -u MAKEFLAGS -u MFLAGS -u MAKELEVEL PATH="$path:$PATH" ${vars[@]+"${vars[@]}"} \
    make -C "${run_dir:-$repo}" --no-print-directory PNPM_STAMP="$tmp/stamp" "$@" >"$tmp/out" 2>&1 || status=$?
}

calls() { ls "$tmp/calls" | sed 's/^[0-9]*-//' | paste -sd ' ' -; }
call() {
  local f=("$tmp/calls/$(printf %03d "$1")"-*)
  echo "${f[0]}"
}
expect_status() { [[ $status -eq $1 ]] || problem "make exited $status, expected $1"; }
expect_calls() { [[ $(calls) == "$*" ]] || problem "the calls were '$(calls)', expected '$*'"; }
expect_line() { grep -qxF -- "$2" "$1" 2>/dev/null || problem "call $(basename "$1") lacks the line '$2'"; }
expect_output() { grep -qF -- "$1" "$tmp/out" || problem "make printed no '$1'"; }
expect_no_secrets() {
  local v
  for v in "${secrets[@]}"; do expect_line "$1" "unset $v"; done
  if grep -qx 'makeflags carry the marker' "$1"; then
    problem "call $(basename "$1") received MAKEFLAGS or MFLAGS holding a variable from the make command line"
  fi
}

# release-compile

rm -f "$tmp/stamp"
run_make "$tmp/bin:$tmp/node-bin" "${exported[@]}" -- release-compile "TAURI_SIGNING_PRIVATE_KEY_PASSWORD=$marker"
expect_status 0
expect_calls node pnpm plutil pnpm
for n in 1 2 3 4; do expect_no_secrets "$(call $n)"; done
expect_line "$(call 2)" "args install --frozen-lockfile"
grep -q "^args -extract plugins.updater.pubkey raw -o .* $config\$" "$(call 3)" ||
  problem "call 3 is not the key check on $config"
expect_line "$(call 4)" "args --dir desktop tauri build --no-bundle --target aarch64-apple-darwin --config $config -- --locked"
expect_line "$(call 4)" "value CARGO_INCREMENTAL=0"
[[ -f $tmp/stamp ]] || problem "the install did not write the stamp"
finish "release-compile with a stale install runs the install, the key check, and the compile without credentials or MAKEFLAGS"

run_make "$tmp/bin:$tmp/node-bin" "${exported[@]}" -- release-compile "TAURI_SIGNING_PRIVATE_KEY_PASSWORD=$marker"
expect_status 0
expect_calls plutil pnpm
for n in 1 2; do expect_no_secrets "$(call $n)"; done
finish "release-compile with a current install runs the key check and the compile without credentials or MAKEFLAGS"

# release-bundle

# Every variable that must not reach the bundler, set to something else.
unwanted=(APPLE_API_KEY=key APPLE_API_ISSUER=issuer APPLE_API_KEY_PATH=/tmp/key.p8 RUST_LOG=debug
  TAURI_CLI_VERBOSITY=2 CI=false TAURI_APP_PATH=/elsewhere APPLE_SIGNING_IDENTITY="Apple Development: Other (ZZZZZ99999)")
bundle_vars=(SIGNING_IDENTITY="$identity" TAURI_SIGNING_PRIVATE_KEY=private TAURI_SIGNING_PRIVATE_KEY_PASSWORD=
  APPLE_CERTIFICATE=certificate APPLE_CERTIFICATE_PASSWORD=password "${unwanted[@]}")
bundle_args="args bundle --target aarch64-apple-darwin --bundles app,dmg --config $config"

expect_bundle_environment() {
  local v
  expect_line "$1" "$bundle_args"
  expect_line "$1" "cwd $repo/desktop"
  expect_line "$1" "value TAURI_APP_PATH=$repo/desktop/src-tauri"
  expect_line "$1" "value TAURI_CLI_VERBOSITY=0"
  expect_line "$1" "value CI=true"
  expect_line "$1" "value APPLE_SIGNING_IDENTITY=$identity"
  for v in RUST_LOG APPLE_API_KEY APPLE_API_ISSUER APPLE_API_KEY_PATH; do expect_line "$1" "unset $v"; done
  for v in TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD; do
    expect_line "$1" "set $v"
  done
}

run_make "$tmp/bin" "${bundle_vars[@]}" APPLE_ID= APPLE_PASSWORD= APPLE_TEAM_ID= -- release-bundle TAURI_CLI="$tmp/bin/tauri"
expect_status 0
expect_calls plutil tauri
expect_bundle_environment "$(call 2)"
for v in APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID; do expect_line "$(call 2)" "unset $v"; done
finish "release-bundle without notarization signs with SIGNING_IDENTITY and passes no notarization variable"

run_make "$tmp/bin" "${bundle_vars[@]}" APPLE_ID=id APPLE_PASSWORD=app-password APPLE_TEAM_ID=ABCDE12345 -- release-bundle TAURI_CLI="$tmp/bin/tauri"
expect_status 0
expect_calls plutil tauri xcrun xcrun
expect_bundle_environment "$(call 2)"
for v in APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID; do expect_line "$(call 2)" "set $v"; done
expect_line "$(call 3)" "args notarytool submit $dmg --apple-id id --password app-password --team-id ABCDE12345 --wait --output-format json"
expect_line "$(call 4)" "args stapler staple $dmg"
expect_output "ok   Apple accepted the DMG (submission 2b7c1e40-0000-4000-8000-000000000001)"
finish "release-bundle with the three notarization variables passes them to the bundler and notarizes the DMG"

run_make "$tmp/bin" "${bundle_vars[@]}" APPLE_ID=id APPLE_PASSWORD=app-password APPLE_TEAM_ID=ABCDE12345 \
  FAKE_NOTARY_SUBMISSION="$rejected" -- release-bundle TAURI_CLI="$tmp/bin/tauri"
[[ $status -ne 0 ]] || problem "make exited 0, expected a failure"
expect_calls plutil tauri xcrun xcrun
expect_line "$(call 4)" "args notarytool log 2b7c1e40-0000-4000-8000-000000000002 --apple-id id --password app-password --team-id ABCDE12345"
expect_output "FAIL Apple did not accept the DMG (submission 2b7c1e40-0000-4000-8000-000000000002): Invalid"
expect_output "fake notarization issue"
finish "release-bundle prints Apple's log and does not staple when Apple does not accept the DMG"

run_make "$tmp/bin" "${bundle_vars[@]}" APPLE_ID=id APPLE_PASSWORD=app-password APPLE_TEAM_ID=ABCDE12345 \
  FAKE_NOTARY_SUBMISSION="Error: HTTP status code: 401. Unable to authenticate." FAKE_NOTARY_EXIT=1 -- release-bundle TAURI_CLI="$tmp/bin/tauri"
[[ $status -ne 0 ]] || problem "make exited 0, expected a failure"
expect_calls plutil tauri xcrun
expect_output "FAIL xcrun notarytool submit exited with status 1"
expect_output "Unable to authenticate"
finish "release-bundle fails without asking for a log or stapling when notarytool fails before a submission exists"

run_make "$tmp/bin" "${bundle_vars[@]}" APPLE_ID=id APPLE_PASSWORD=app-password APPLE_TEAM_ID=ABCDE12345 \
  FAKE_NOTARY_EXIT=1 -- release-bundle TAURI_CLI="$tmp/bin/tauri"
[[ $status -ne 0 ]] || problem "make exited 0, expected a failure"
expect_calls plutil tauri xcrun xcrun
expect_line "$(call 4)" "args notarytool log 2b7c1e40-0000-4000-8000-000000000001 --apple-id id --password app-password --team-id ABCDE12345"
expect_output "FAIL xcrun notarytool submit exited with status 1 for submission 2b7c1e40-0000-4000-8000-000000000001, whose status is Accepted"
finish "release-bundle does not staple when notarytool exits with an error, even with the status Accepted"

run_make "$tmp/bin" "${bundle_vars[@]}" -- -n release-bundle
expect_status 0
command=$(grep -F ' bundle --target ' "$tmp/out" || true)
[[ $command =~ (^|[[:space:]])"node ./node_modules/@tauri-apps/cli/tauri.js bundle --target " ]] ||
  problem "the bundle command does not run the Tauri CLI's entry script with node: $command"
[[ $command != *pnpm* ]] || problem "the bundle command runs pnpm: $command"
finish "release-bundle runs the Tauri CLI's entry script with node and not through pnpm"

# A copy of the repo whose path holds a space, with a fake entry script where
# TAURI_CLI looks for the real one. The fake writes its arguments as JSON, so a
# split argument shows, and then runs the recorder.
spaced="$(cd "$tmp" && pwd -P)/with space/repo"
cli_dir="$spaced/desktop/node_modules/@tauri-apps/cli"
mkdir -p "$spaced/desktop/src-tauri" "$cli_dir"
cp "$repo/Makefile" "$spaced/"
cp -R "$repo/scripts" "$spaced/"
cp "$repo/desktop/src-tauri/tauri.conf.json" "$repo/desktop/src-tauri/tauri.release.conf.json" "$spaced/desktop/src-tauri/"
cat >"$cli_dir/tauri.js" <<EOF
const args = process.argv.slice(2);
require("fs").writeFileSync("$tmp/entry-args", JSON.stringify(args));
require("child_process").execFileSync("$tmp/bin/tauri", args, { stdio: "inherit" });
EOF
spaced_config="$spaced/desktop/src-tauri/tauri.release.conf.json"
rm -f "$tmp/entry-args"
run_dir=$spaced run_make "$tmp/bin" "${bundle_vars[@]}" APPLE_ID= APPLE_PASSWORD= APPLE_TEAM_ID= -- release-bundle
expect_status 0
expect_calls plutil tauri
expected_args='["bundle","--target","aarch64-apple-darwin","--bundles","app,dmg","--config","'"$spaced_config"'"]'
[[ $(cat "$tmp/entry-args" 2>/dev/null) == "$expected_args" ]] ||
  problem "the entry script received $(cat "$tmp/entry-args" 2>/dev/null || echo nothing), expected $expected_args"
expect_line "$(call 2)" "cwd $spaced/desktop"
expect_line "$(call 2)" "value TAURI_APP_PATH=$spaced/desktop/src-tauri"
finish "release-bundle runs the entry script with node in a checkout whose path holds a space"

run_make "$tmp/bin" "${bundle_vars[@]}" APPLE_ID=id -- release-bundle
expect_status 2
expect_calls
expect_output "Notarizing needs APPLE_ID, APPLE_PASSWORD, and APPLE_TEAM_ID together. Missing: APPLE_PASSWORD APPLE_TEAM_ID"
finish "release-bundle with only APPLE_ID stops before running anything"

run_make "$tmp/bin" "${bundle_vars[@]}" APPLE_ID=id APPLE_PASSWORD=app-password APPLE_TEAM_ID= -- release-bundle
expect_status 2
expect_calls
expect_output "Missing: APPLE_TEAM_ID"
finish "release-bundle with an empty APPLE_TEAM_ID stops before running anything"

run_make "$tmp/bin" "${bundle_vars[@]}" -- release-bundle SIGNING_IDENTITY=$' \t '
expect_status 2
expect_calls
expect_output "Set SIGNING_IDENTITY"
finish "release-bundle with a blank SIGNING_IDENTITY stops before running anything"

run_make "$tmp/bin" "${bundle_vars[@]}" -- release-bundle TAURI_SIGNING_PRIVATE_KEY=
expect_status 2
expect_calls
expect_output "Set TAURI_SIGNING_PRIVATE_KEY"
finish "release-bundle without TAURI_SIGNING_PRIVATE_KEY stops before running anything"

# build and debug-app

expect_ad_hoc() {
  local v
  expect_line "$1" "unset APPLE_SIGNING_IDENTITY"
  for v in "${apple_vars[@]}"; do expect_line "$1" "unset $v"; done
}
build_args="args --dir desktop tauri build --bundles app"
build_check="args --verify --deep --strict target/release/bundle/macos/Switchboard.app"

run_make "$tmp/bin" "${exported[@]}" APPLE_SIGNING_IDENTITY="$identity" -- build
expect_status 0
expect_calls pnpm codesign
expect_line "$(call 1)" "$build_args"
expect_ad_hoc "$(call 1)"
expect_line "$(call 2)" "$build_check"
finish "build without SIGNING_IDENTITY signs ad hoc and passes no Apple variable"

run_make "$tmp/bin" "${exported[@]}" APPLE_SIGNING_IDENTITY="$identity" SIGNING_IDENTITY=$' \t ' -- build
expect_status 0
expect_calls pnpm codesign
expect_ad_hoc "$(call 1)"
finish "build with a blank SIGNING_IDENTITY signs ad hoc and passes no Apple variable"

for where in environment "command line"; do
  if [[ $where == environment ]]; then
    run_make "$tmp/bin" "${exported[@]}" SIGNING_IDENTITY="$identity" -- build
  else
    run_make "$tmp/bin" "${exported[@]}" -- build SIGNING_IDENTITY="$identity"
  fi
  expect_status 0
  expect_calls pnpm codesign
  expect_line "$(call 1)" "$build_args"
  expect_line "$(call 1)" "value APPLE_SIGNING_IDENTITY=$identity"
  for v in "${apple_vars[@]}"; do expect_line "$(call 1)" "unset $v"; done
  finish "build with SIGNING_IDENTITY from the $where signs with it and passes no other Apple variable"
done

run_make "$tmp/bin" "${exported[@]}" APPLE_SIGNING_IDENTITY="$identity" SIGNING_IDENTITY="$identity" -- -n debug-app
expect_status 0
command=$(grep 'tauri build --debug' "$tmp/out" || true)
if [[ -z $command ]]; then
  problem "make -n debug-app printed no build command"
else
  rm -rf "$tmp/calls" "$tmp/count"
  mkdir "$tmp/calls"
  (cd "$repo" && env PATH="$tmp/bin:$PATH" "${exported[@]}" APPLE_SIGNING_IDENTITY="$identity" SIGNING_IDENTITY="$identity" \
    sh -c "$command") >"$tmp/out" 2>&1 || problem "the build command exited $?"
  expect_calls pnpm
  grep -q "^args --dir desktop tauri build --debug --bundles app --config " "$(call 1)" ||
    problem "the build command is not a debug build of the app"
  expect_ad_hoc "$(call 1)"
fi
finish "debug-app's build command signs ad hoc even with SIGNING_IDENTITY set"

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all release-env tests passed"
