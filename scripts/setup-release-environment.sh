#!/usr/bin/env bash
# One-time setup of the GitHub side of releases, run by the maintainer with
# gh signed in to the account that administers the repository: the `release`
# environment, limited to the branch main, with no required reviewer and with
# administrator bypass off; its six secrets and two variables; release
# immutability; and Dependabot alerts. Asks before it changes anything, and
# checks every typed value first. Running it again updates the same settings.
#
# Every value reaches gh on standard input, because other processes can read a
# command's arguments: a typed value through printf, a shell builtin, and a file
# through redirection. Never a here-string, which bash 3.2 writes to a
# temporary file.
#
# Usage: scripts/setup-release-environment.sh <owner/repository>
set -euo pipefail

usage() {
  echo "usage: scripts/setup-release-environment.sh <owner/repository>" >&2
  exit 2
}
[[ $# -eq 1 ]] || usage
slug=$1
[[ $slug =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || usage

changed=
stop() {
  echo "FAIL $1"
  if [[ -n $changed ]]; then
    echo "     The steps above that printed ok are done. Fix this and run the script again."
  else
    echo "     Nothing was changed."
  fi
  exit 1
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# Read before the first question, so that a maintainer who is not signed in, or
# not an administrator, learns it before typing any value.
admin=$(gh api "repos/$slug" --jq .permissions.admin) ||
  stop "gh could not read $slug. Sign in with 'gh auth login' as the account that administers the repository, and run this script again."
[[ $admin == true ]] ||
  stop "the account gh is signed in to is not an administrator of $slug. Sign in with 'gh auth login' as the account that administers it, and run this script again."

cat <<EOF
This script changes these settings of $slug on GitHub:

  - It creates or updates the environment 'release', limited to runs on the
    branch main, with no required reviewer and with administrator bypass
    turned off.
  - It stores six secrets in that environment: APPLE_CERTIFICATE,
    APPLE_CERTIFICATE_PASSWORD, APPLE_ID, APPLE_PASSWORD,
    TAURI_SIGNING_PRIVATE_KEY, and TAURI_SIGNING_PRIVATE_KEY_PASSWORD.
  - It stores two variables in that environment: APPLE_SIGNING_IDENTITY and
    APPLE_TEAM_ID.
  - It turns on release immutability and Dependabot alerts.

It asks for each value first, and changes nothing until every value is checked.
EOF
printf 'Type yes to continue: '
read -r answer || answer=
if [[ $answer != yes ]]; then
  echo "Stopped. Nothing was changed."
  exit 1
fi

# ask <name> <description>: prints the name and what the value is, and reads
# one line into $value.
ask() {
  printf '\n%s\n%s\n> ' "$1" "$2"
  read -r value || value=
}
# ask_hidden <name> <description>: the same, without showing what is typed, and
# keeping leading and trailing spaces, which a password can hold.
ask_hidden() {
  printf '\n%s\n%s It is not shown as you type.\n> ' "$1" "$2"
  IFS= read -r -s value || value=
  echo
}
# path_value <name>: $value with a leading ~/ expanded, which must be a
# readable file that is not empty.
path_value() {
  [[ -n $value ]] || stop "$1 is empty"
  if [[ $value == "~/"* ]]; then value="$HOME/${value#"~/"}"; fi
  [[ -f $value ]] || stop "$1: '$value' is not a file"
  [[ -r $value ]] || stop "$1: '$value' is unreadable"
  [[ -s $value ]] || stop "$1: '$value' is empty"
}

ask APPLE_SIGNING_IDENTITY "The certificate's full name, which 'security find-identity -v -p codesigning' prints in quotes and which starts with 'Developer ID Application:'. Not a name that starts with 'Apple Development:' or 'Developer ID Installer:'."
identity=$value
if [[ $identity == \"*\" || $identity == \'*\' ]]; then
  identity=${identity:1:${#identity}-2}
fi
identity_form='^Developer ID Application: .+ \(([A-Z0-9]{10})\)$'
[[ $identity =~ $identity_form ]] ||
  stop "APPLE_SIGNING_IDENTITY: '$identity' does not have the form 'Developer ID Application: <name> (<10-character team id>)'"
team_id=${BASH_REMATCH[1]}
echo "APPLE_TEAM_ID is $team_id, taken from the name."

ask APPLE_CERTIFICATE "The path of the .p12 file you exported with the certificate and its private key. Not the .cer file downloaded from Apple, which holds no private key."
path_value APPLE_CERTIFICATE
[[ $value != *.[cC][eE][rR] ]] ||
  stop "APPLE_CERTIFICATE: '$value' is a .cer file, which holds no private key; export the certificate from Keychain Access as a .p12 file"
certificate=$value

ask_hidden APPLE_CERTIFICATE_PASSWORD "The password you set when you exported the .p12 file. Not your Mac's login password."
[[ -n $value ]] || stop "APPLE_CERTIFICATE_PASSWORD is empty"
certificate_password=$value

ask APPLE_ID "The email address of the Apple ID that belongs to the developer team."
[[ -n $value ]] || stop "APPLE_ID is empty"
apple_id=$value

ask_hidden APPLE_PASSWORD "The app-specific password labeled 'Switchboard notarization'. Not the Apple ID's own password."
[[ -n $value ]] || stop "APPLE_PASSWORD is empty"
apple_password=$value

ask TAURI_SIGNING_PRIVATE_KEY "The path of the update key's private file, ~/.tauri/switchboard-updater.key unless you saved it elsewhere. Not the .pub file beside it."
path_value TAURI_SIGNING_PRIVATE_KEY
[[ $value != *.[pP][uU][bB] ]] ||
  stop "TAURI_SIGNING_PRIVATE_KEY: '$value' is the public key; give the private key's file, which has the same name without .pub"
key=$value

ask_hidden TAURI_SIGNING_PRIVATE_KEY_PASSWORD "The password you set when you generated the update key. Not the .p12 file's password."
[[ -n $value ]] || stop "TAURI_SIGNING_PRIVATE_KEY_PASSWORD is empty"
key_password=$value
value=
echo

# gh_read <arguments...>: gh api for a read, printing its output. Returns 4 when
# GitHub answered 404, and 1 for any other failure, with gh's message on stderr.
gh_read() {
  local status=0
  gh api "$@" 2>"$tmp/error" || status=$?
  if ((status)); then
    if grep -q "HTTP 404" "$tmp/error"; then status=4; else
      cat "$tmp/error" >&2
      status=1
    fi
  fi
  return "$status"
}

# Read before any change, so that a policy for another branch or a tag stops
# the script with nothing changed. A missing environment has no policies.
policies_path="repos/$slug/environments/release/deployment-branch-policies"
status=0
policies=$(gh_read --paginate "$policies_path?per_page=100" --jq '.branch_policies[] | "\(.type)|\(.name)"') || status=$?
case $status in
  0) ;;
  4) policies= ;;
  *) stop "gh could not read the release environment's branch policies" ;;
esac
has_main=
others=
while IFS= read -r policy; do
  [[ -n $policy ]] || continue
  if [[ $policy == "branch|main" ]]; then has_main=1; else others="$others '${policy#*|}' (${policy%%|*})"; fi
done <<EOF
$policies
EOF
[[ -z $others ]] ||
  stop "the release environment also allows$others. Delete those in the repository's Settings, under Environments and release, and run this script again."

# can_admins_bypass is not in GitHub's REST API description, but GitHub accepts
# it, and a request without it turns the bypass back on, so it is sent every
# time. If GitHub refuses the request with 422, it is sent again without the
# field, and the browser step at the end turns the bypass off.
environment='{"reviewers":[],"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}'
status=0
printf '%s' "$environment,\"can_admins_bypass\":false}" |
  gh api -X PUT "repos/$slug/environments/release" --input - >/dev/null 2>"$tmp/error" || status=$?
if ((status)) && grep -q "HTTP 422" "$tmp/error"; then
  echo "note GitHub refused the request that turns administrator bypass off: $(tr '\n' ' ' <"$tmp/error")"
  echo "     Sending it again without can_admins_bypass."
  status=0
  printf '%s' "$environment}" |
    gh api -X PUT "repos/$slug/environments/release" --input - >/dev/null 2>"$tmp/error" || status=$?
fi
if ((status)); then
  cat "$tmp/error" >&2
  stop "gh could not create or update the release environment"
fi
changed=1
echo "ok   the release environment exists, with no required reviewer"
bypass=$(gh api "repos/$slug/environments/release" --jq .can_admins_bypass) ||
  stop "gh could not read the release environment back"

if [[ -n $has_main ]]; then
  echo "ok   the release environment already allows the branch main"
else
  gh api -X POST "$policies_path" -f name=main -f type=branch >/dev/null ||
    stop "gh could not limit the release environment to the branch main"
  echo "ok   the release environment allows only the branch main"
fi

# set_secret <name>: sets the secret from standard input.
set_secret() {
  gh secret set "$1" --env release --repo "$slug" >/dev/null || stop "gh could not set the secret $1"
  echo "ok   set the secret $1"
}
set_variable() {
  gh variable set "$1" --env release --repo "$slug" >/dev/null || stop "gh could not set the variable $1"
  echo "ok   set the variable $1"
}
base64 <"$certificate" | tr -d '\n' | set_secret APPLE_CERTIFICATE
printf '%s' "$certificate_password" | set_secret APPLE_CERTIFICATE_PASSWORD
printf '%s' "$apple_id" | set_secret APPLE_ID
printf '%s' "$apple_password" | set_secret APPLE_PASSWORD
set_secret TAURI_SIGNING_PRIVATE_KEY <"$key"
printf '%s' "$key_password" | set_secret TAURI_SIGNING_PRIVATE_KEY_PASSWORD
printf '%s' "$identity" | set_variable APPLE_SIGNING_IDENTITY
printf '%s' "$team_id" | set_variable APPLE_TEAM_ID
certificate_password=
apple_password=
key_password=

# While immutability is off, GitHub's documentation gives 404, and the real
# repository answered 200 with enabled false.
status=0
immutable=$(gh_read "repos/$slug/immutable-releases" --jq .enabled) || status=$?
((status == 0 || status == 4)) || stop "gh could not read whether releases are immutable"
if [[ $status -eq 0 && $immutable == true ]]; then
  echo "ok   release immutability is already on"
else
  gh api -X PUT "repos/$slug/immutable-releases" >/dev/null || stop "gh could not turn on release immutability"
  echo "ok   turned on release immutability"
fi
gh api -X PUT "repos/$slug/vulnerability-alerts" >/dev/null || stop "gh could not turn on Dependabot alerts"
echo "ok   Dependabot alerts are on"

echo
echo "The release environment now holds these secrets:"
gh secret list --env release --repo "$slug" --json name --jq '.[].name' | sed 's/^/  /'
echo "and these variables:"
gh variable list --env release --repo "$slug" --json name,value --jq '.[] | "\(.name)=\(.value)"' | sed 's/^/  /'

if [[ $bypass != false ]]; then
  cat <<EOF

One step is left, in a browser, because GitHub reported that administrators can
still bypass the environment's rules:
  1. Open https://github.com/$slug/settings/environments.
  2. Choose release.
  3. Clear "Allow administrators to bypass configured protection rules".
  4. Click "Save protection rules".
EOF
else
  echo
  echo "Done. Administrators cannot bypass the release environment's rules."
fi
