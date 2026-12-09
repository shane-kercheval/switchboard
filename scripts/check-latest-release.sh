#!/usr/bin/env bash
# Run by the release workflow after it publishes a release. Makes the two
# requests an installed app makes: releases/latest/download/latest.json must
# name the version, and the archive URL in it must download. Tries again every
# 10 seconds for up to five minutes, because GitHub can serve the previous
# release's files for a short time after a publish.
#
# Usage: scripts/check-latest-release.sh <version> <owner/repository>
set -euo pipefail

usage() {
  echo "usage: scripts/check-latest-release.sh <version> <owner/repository>" >&2
  exit 2
}
[[ $# -eq 2 ]] || usage
version=$1
slug=$2
interval=${CHECK_LATEST_RELEASE_INTERVAL:-10}
limit=${CHECK_LATEST_RELEASE_LIMIT:-300}
manifest_url="https://github.com/$slug/releases/latest/download/latest.json"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

read_manifest='
const fs = require("node:fs");
try {
  const manifest = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
  const url = manifest?.platforms?.["darwin-aarch64"]?.url;
  if (typeof manifest?.version !== "string") throw new Error("the manifest has no version");
  if (typeof url !== "string") throw new Error("the manifest has no platforms.darwin-aarch64.url");
  process.stdout.write(`${manifest.version}\n${url}\n`);
} catch (error) {
  console.error(error.message);
  process.exit(1);
}'

# attempt: makes both requests once. Returns 0 when both pass, and otherwise
# sets $last to what went wrong.
attempt() {
  local fields manifest_version url
  if ! curl --fail --silent --show-error --location --max-time 60 \
    --output "$tmp/latest.json" "$manifest_url" 2>"$tmp/error"; then
    last="the request for $manifest_url failed: $(cat "$tmp/error")"
    return 1
  fi
  if ! fields=$(node -e "$read_manifest" "$tmp/latest.json" 2>"$tmp/error"); then
    last="$manifest_url could not be read: $(cat "$tmp/error"). It held:
$(head -c 2000 "$tmp/latest.json")"
    return 1
  fi
  {
    IFS= read -r manifest_version
    IFS= read -r url
  } <<<"$fields"
  if [[ $manifest_version != "$version" ]]; then
    last="$manifest_url names version '$manifest_version', not $version"
    return 1
  fi
  if ! curl --fail --silent --show-error --location --max-time 300 \
    --output /dev/null "$url" 2>"$tmp/error"; then
    last="the manifest names version $version, and the download of its archive, $url, failed: $(cat "$tmp/error")"
    return 1
  fi
  echo "ok   $manifest_url names version $version, and its archive downloads"
}

start=$SECONDS
last=
waited=
until attempt; do
  if ((SECONDS - start >= limit)); then
    echo "FAIL installed apps cannot get version $version yet, after $((limit / 60)) minutes of checks. The last check found that $last"
    echo "     The release is published. Do not start the workflow again; give this run's URL to an agent."
    exit 1
  fi
  if [[ -z $waited ]]; then
    echo "wait $last; checking every $interval seconds for up to $((limit / 60)) minutes"
    waited=1
  fi
  sleep "$interval"
done
