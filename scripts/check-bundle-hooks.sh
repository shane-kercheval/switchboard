#!/usr/bin/env bash
# Fails if a Tauri config that `tauri bundle` reads could set a bundle hook,
# which would run on the machine that holds the signing keys. In the Tauri
# directory tauri.conf.json must exist, and only it and tauri.release.conf.json
# may: any other file whose name starts with "tauri", in any letter case, fails,
# because Tauri merges platform configs and JSON5 or TOML configs without a
# --config flag, and macOS opens a file whose name differs only in case. Each allowed
# file, and each config given after the directory, must be strict JSON whose
# `build` object has neither `beforeBundleCommand` nor `before-bundle-command`.
# Node parses it, so an escaped key is read as Tauri reads it.
#
# Usage: scripts/check-bundle-hooks.sh <Tauri directory> [<config passed with --config>...]
set -euo pipefail

if [[ $# -lt 1 || ! -d $1 ]]; then
  echo "usage: scripts/check-bundle-hooks.sh <Tauri directory> [<config passed with --config>...]" >&2
  exit 2
fi
dir=${1%/}
shift

failed=0
configs=()
main_found=
shopt -s nullglob nocaseglob
for file in "$dir"/tauri*; do
  case $(basename "$file") in
    tauri.conf.json)
      configs+=("$file")
      main_found=1
      ;;
    tauri.release.conf.json) configs+=("$file") ;;
    *)
      echo "$file is not tauri.conf.json or tauri.release.conf.json, and Tauri could read it while bundling" >&2
      failed=1
      ;;
  esac
done
shopt -u nullglob nocaseglob
if [[ -z $main_found ]]; then
  echo "$dir/tauri.conf.json does not exist, so this check cannot tell which config Tauri reads" >&2
  failed=1
fi
configs+=("$@")

for file in ${configs[@]+"${configs[@]}"}; do
  node -e '
    const fs = require("fs");
    const file = process.argv[1];
    let text;
    try {
      text = fs.readFileSync(file, "utf8");
    } catch (error) {
      console.error(`${file} cannot be read: ${error.message}`);
      process.exit(1);
    }
    let config;
    try {
      config = JSON.parse(text);
    } catch (error) {
      console.error(`${file} is not strict JSON, so this check cannot read it: ${error.message}`);
      process.exit(1);
    }
    const build = config !== null && typeof config === "object" ? config.build : undefined;
    const hooks = ["beforeBundleCommand", "before-bundle-command"].filter(
      (key) => build !== null && typeof build === "object" && Object.hasOwn(build, key),
    );
    if (hooks.length > 0) {
      console.error(`${file} sets a bundle hook (${hooks.join(", ")}), which would run where the signing keys are`);
      process.exit(1);
    }
  ' "$file" || failed=1
done
exit "$failed"
