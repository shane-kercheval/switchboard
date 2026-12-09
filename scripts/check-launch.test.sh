#!/usr/bin/env bash
# Tests for scripts/check-launch.sh, run on small shell scripts that stand in
# for the app. Each stand-in that keeps running writes its process id to
# $STANDIN_PID and then replaces itself with sleep, so the id stays its own.
#
# Run: make test-scripts
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/scripts/check-launch.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
out="$tmp/out"
failures=0
export STANDIN_PID="$tmp/standin.pid" STANDIN_HOME="$tmp/standin.home"

pass() { echo "ok   $1"; }
fail_test() {
  echo "FAIL $1: $2"
  sed 's/^/     | /' "$out"
  failures=$((failures + 1))
}

# standin <name> <body>: writes an executable script with that body.
standin() {
  printf '#!/usr/bin/env bash\n%s\n' "$2" >"$tmp/$1"
  chmod +x "$tmp/$1"
}
standin running 'echo $$ >"$STANDIN_PID"; exec sleep 1000'
standin exits-0 'exit 0'
standin exits-1 'echo "the store is missing"; exit 1'
standin aborts 'kill -ABRT $$'
standin reports 'echo $$ >"$STANDIN_PID"; echo "Switchboard can'"'"'t start: the store is locked" >&2; exec sleep 1000'
standin ignores-term 'echo $$ >"$STANDIN_PID"; trap "" TERM; exec sleep 1000'
standin records-home 'echo $$ >"$STANDIN_PID"; echo "$HOME" >"$STANDIN_HOME"; ls -A "$HOME" >"$STANDIN_HOME.contents"; exec sleep 1000'
printf 'not executable\n' >"$tmp/plain"

# launch <stand-in>: runs the script on it. Sets status.
launch() {
  rm -f "$STANDIN_PID"
  status=0
  CHECK_LAUNCH_WAIT=2 CHECK_LAUNCH_GRACE=1 "$script" "$tmp/$1" >"$out" 2>&1 || status=$?
}
stopped() { [[ -s $STANDIN_PID ]] && ! kill -0 "$(cat "$STANDIN_PID")" 2>/dev/null; }

launch running
name="an app that keeps running passes and is not running afterwards"
if [[ $status -eq 0 ]] && stopped && grep -qF "ok   " "$out"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

launch exits-0
name="an app that exits with status 0 at once fails"
if [[ $status -eq 1 ]] && grep -qF "exited with status 0" "$out"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

launch exits-1
name="an app that exits with status 1 fails and its output is printed"
if [[ $status -eq 1 ]] && grep -qF "exited with status 1" "$out" && grep -qF "| the store is missing" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

launch aborts
name="an app that aborts fails"
if [[ $status -eq 1 ]] && grep -qF "exited with status 134" "$out"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

launch reports
name="an app that writes \"Switchboard can't start\" and keeps running fails and is not running afterwards"
if [[ $status -eq 1 ]] && stopped && grep -qF "wrote 'Switchboard can't start'" "$out" && grep -qF "the store is locked" "$out"; then
  pass "$name"
else
  fail_test "$name" "exit status $status"
fi

launch ignores-term
name="an app that ignores SIGTERM passes and is not running afterwards"
if [[ $status -eq 0 ]] && stopped && grep -qF "sent SIGKILL" "$out"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

launch records-home
recorded=$(cat "$STANDIN_HOME" 2>/dev/null || true)
name="the app gets a new, empty HOME that is deleted after the run"
if [[ $status -eq 0 && -n $recorded && $recorded != "$HOME" && ! -s $STANDIN_HOME.contents && ! -e $recorded ]]; then
  pass "$name"
else
  fail_test "$name" "exit status $status, HOME was '$recorded'"
fi

title=$(sed -n 's/^title="\(.*\)"$/\1/p' "$script")
name="the title the script searches for is the one abort_startup writes"
if [[ -n $title ]] && grep -qF "const TITLE: &str = \"$title\";" "$repo/desktop/src-tauri/src/lib.rs"; then
  pass "$name"
else
  fail_test "$name" "the script searches for '$title', and lib.rs has no such TITLE"
fi

launch plain
name="a file that is not executable fails"
if [[ $status -eq 1 ]] && grep -qF "is not an executable file" "$out"; then pass "$name"; else fail_test "$name" "exit status $status"; fi

if ((failures > 0)); then
  echo "$failures test(s) failed"
  exit 1
fi
echo "all check-launch tests passed"
