#!/usr/bin/env bash
# Prints the app's version: the `version` line of the [workspace.package] table
# in the repository's root Cargo.toml, which every crate and the bundle inherit.
#
# Usage: scripts/workspace-version.sh
set -euo pipefail

manifest="$(cd "$(dirname "$0")/.." && pwd)/Cargo.toml"
awk '
  /^\[/ { in_table = ($0 == "[workspace.package]") }
  in_table && /^version[ \t]*=/ { gsub(/^version[ \t]*=[ \t]*"|"[ \t]*$/, ""); print; found = 1; exit }
  END { exit !found }
' "$manifest" || {
  echo "no version line in [workspace.package] of $manifest" >&2
  exit 1
}
