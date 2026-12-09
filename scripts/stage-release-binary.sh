#!/usr/bin/env bash
# Checks the executable that the release workflow's build job uploaded, and
# copies it to the path given, where release-bundle reads it. The release job
# runs this on the machine that holds the signing keys, so it reads the file and
# never executes it. Artifact upload does not keep a file's mode, so the copy is
# given mode 755.
#
# Usage: scripts/stage-release-binary.sh <download directory> <destination path>
set -euo pipefail

usage() {
  echo "usage: scripts/stage-release-binary.sh <download directory> <destination path>" >&2
  exit 2
}
[[ $# -eq 2 ]] || usage
dir=$1
destination=$2
file="$dir/switchboard-app"

fail() {
  echo "FAIL $1" >&2
  exit 1
}

[[ -d $dir && ! -L $dir ]] || fail "$dir is not a directory"
# Counted with NUL separators, so a name holding a newline counts once.
entries=$(find "$dir" -mindepth 1 -maxdepth 1 -print0 | tr -dc '\0' | wc -c | tr -d ' ')
[[ $entries -eq 1 ]] || fail "$dir holds $entries entries, and the build job uploads exactly one file"
[[ -e $file || -L $file ]] || fail "$dir holds no file named switchboard-app"
[[ -f $file && ! -L $file ]] || fail "$file is not a regular file"
kind=$(file -b "$file")
[[ $kind == "Mach-O 64-bit executable arm64" ]] || fail "$file is '$kind', not an arm64 executable"

mkdir -p "$(dirname "$destination")"
cp "$file" "$destination"
chmod 755 "$destination"
echo "ok   staged $destination"
