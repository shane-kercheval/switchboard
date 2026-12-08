#!/usr/bin/env bash
# Fails if a Tauri config file in the given directory sets a bundle hook
# (`beforeBundleCommand`, or `before-bundle-command` in TOML). `tauri bundle`
# runs that hook on the machine that holds the signing keys. A Tauri config file
# is any file whose name starts with `tauri` or `Tauri` and ends in .json,
# .json5, or .toml: the main config, the release overlay, and each
# platform-specific file that Tauri merges without a --config flag. The check
# matches the files' text and parses none of the three formats.
#
# Usage: scripts/check-bundle-hooks.sh <directory>
set -euo pipefail

if [[ $# -ne 1 || ! -d $1 ]]; then
  echo "usage: scripts/check-bundle-hooks.sh <directory>" >&2
  exit 2
fi

shopt -s nullglob
hooks=0
for file in "$1"/[tT]auri*.json "$1"/[tT]auri*.json5 "$1"/[tT]auri*.toml; do
  if grep -nE 'beforeBundleCommand|before-bundle-command' "$file" >&2; then
    echo "$file sets a bundle hook, which would run where the signing keys are" >&2
    hooks=1
  fi
done
exit "$hooks"
