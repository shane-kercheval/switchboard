#!/usr/bin/env bash
# Starts a release executable with HOME set to a new temporary directory, and
# fails if the process exits within 30 seconds or writes "Switchboard can't
# start", the title that abort_startup in desktop/src-tauri/src/lib.rs writes
# before it shows a dialog that keeps the process running. A release build
# ignores SWITCHBOARD_CONFIG_DIR and reads HOME for its config directory, so no
# real config, project store, or session lock is touched. Do not run it on a Mac
# where Switchboard is running: the single-instance plugin hands the launch to
# the running app, and the new process exits.
#
# Usage: scripts/check-launch.sh <executable>
set -euo pipefail

usage() {
  echo "usage: scripts/check-launch.sh <executable>" >&2
  exit 2
}
[[ $# -eq 1 ]] || usage
executable=$1
wait_seconds=${CHECK_LAUNCH_WAIT:-30}
grace=${CHECK_LAUNCH_GRACE:-5}
title="Switchboard can't start"

if [[ ! -f $executable || ! -x $executable ]]; then
  echo "FAIL $executable is not an executable file"
  exit 1
fi
[[ $executable == */* ]] || executable="./$executable"

tmp=$(mktemp -d)
mkdir "$tmp/home"
pid=
cleanup() {
  if [[ -n $pid ]]; then kill -KILL "$pid" 2>/dev/null || true; fi
  rm -rf "$tmp"
}
trap cleanup EXIT

HOME="$tmp/home" "$executable" </dev/null >"$tmp/output" 2>&1 &
pid=$!

# A child that has exited stays a zombie until bash collects it, and kill -0
# still succeeds on a zombie.
running() { kill -0 "$pid" 2>/dev/null && [[ $(ps -o stat= -p "$pid" 2>/dev/null) != Z* ]]; }
reported() { grep -qF "$title" "$tmp/output"; }
print_output() { sed 's/^/     | /' "$tmp/output"; }
stop_process() {
  kill -TERM "$pid" 2>/dev/null || true
  local waited=0
  while running && ((waited < grace)); do
    sleep 1
    waited=$((waited + 1))
  done
  if running; then
    echo "     it was still running $grace seconds after SIGTERM, so it was sent SIGKILL"
    kill -KILL "$pid" 2>/dev/null || true
  fi
  wait "$pid" 2>/dev/null || true
  pid=
}

elapsed=0
while ((elapsed < wait_seconds)) && running && ! reported; do
  sleep 1
  elapsed=$((elapsed + 1))
done

if ! running; then
  status=0
  wait "$pid" || status=$?
  pid=
  echo "FAIL $executable exited with status $status within $wait_seconds seconds of starting. Its output:"
  print_output
  exit 1
fi
if reported; then
  echo "FAIL $executable wrote '$title'. Its output:"
  print_output
  stop_process
  exit 1
fi
stop_process
echo "ok   $executable ran for $wait_seconds seconds and did not report that it cannot start"
