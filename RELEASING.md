# Releasing Switchboard

A release is one run of the release workflow on GitHub. The run builds the app from the newest commit on `main`, signs and notarizes it, checks the result, and publishes a GitHub Release that holds the DMG, the update archive, its signature, and the update manifest. You start it in a browser and type only the version number.

## Release a version

1. Open the repository's [Actions tab](https://github.com/shane-kercheval/switchboard/actions/workflows/release.yml), choose the **release** workflow, and click **Run workflow**.
2. In the form, keep `main` as the branch, and type the version number without a leading `v`, such as `0.2.0`. It must be greater than the newest version on the repository's [Releases page](https://github.com/shane-kercheval/switchboard/releases) that is not labeled **Draft**.
3. Click the form's **Run workflow** button.

The run waits for the tests on that commit if they are still running, then builds, signs, notarizes, checks, and publishes the release. Its last step checks that installed apps can download the new release. When the run shows a green check, the release is done.

## Test a release before users get it

1. Start the workflow as above, and check **Keep as draft** in the form. The run stops after it creates a draft release, which only people with write access to the repository can see.
2. When the run finishes, quit Switchboard. Open the draft on the [Releases page](https://github.com/shane-kercheval/switchboard/releases) in a browser, download `Switchboard.dmg`, open it, and drag the app to Applications, replacing the installed copy.
3. Run the smoke test:
   - The app opens after one confirmation that it was downloaded from the internet, and macOS shows no malware warning.
   - A project loads.
   - An agent answers a message.
   - **Switchboard > About Switchboard** shows the new version.
4. On the Releases page, click the pencil icon on the draft to open its edit form. The description holds notes that GitHub generated from the merged pull requests. To publish your own release notes, replace the description with them. Then click **Publish release** at the bottom of the form. Leave the form's other fields as they are. Do not add, replace, or delete the draft's files.

## When something goes wrong

**A run that failed or was cancelled before it published, or a draft you will not publish.** Start the workflow again with the same version. The new run deletes that version's draft, if one exists, before it creates the release, and it never changes a published release. Notes you edited on that draft are deleted with it. If the new run fails at the same step, give its URL to an agent.

**A refused version.** The step "Check the version, the tag, and the tests" refuses a version that is not greater than the newest published one, or whose tag already exists. The step "Publish the release" refuses it too when a release with that version or a greater one was published while the run was building. Start the workflow again with a greater version. If the message says the version is already published, an earlier run published it: do not start the workflow again for that version, and if that run failed, give its URL to an agent.

**Tests that did not pass.** For a completed `hygiene` run that did not pass, the release check gives the run's URL. If a newer push to `main` cancelled the run or came after it, start the release again to build the newer commit. If the message says `concluded 'failure'`, check the jobs on the run's page. "The job was not acquired by Runner of type hosted even after multiple attempts" means GitHub had no runner for the job. When that is the only reason jobs did not pass, the run retries them on its own, up to attempt 3, so wait while a new attempt is queued or running. When an attempt passes, start the release again; it builds the commit `main` points to at that time. Give the URL to an agent if the run failed for another reason, or if a few minutes after the latest attempt ended none is queued or running and the run still has not passed.

**A failed notarization.** The step "Sign, notarize, and bundle" fails, nothing is published, and the step's log shows Apple's reason. Give the run's URL to an agent.

**A failed check after publishing.** The step "Check that installed apps get the release" failed: the release is published, but `releases/latest` did not serve it within five minutes. Do not start the workflow again, because the release exists. Give the run's URL to an agent.

**A bad release.** Delete the release on its page, and publish a fix under a greater version. An app that has downloaded the deleted release and not installed it discards it at its next check, when the manifest names an older version. When no published release remains, the manifest URL returns 404, which the app treats as a failed check, so an app that downloaded the deleted release keeps it and can still install it. An app that has installed it keeps it until the fix arrives, because apps only move to a greater version. The tag name of a deleted release cannot be used again.

**A lost update key.** Installed apps can never accept another update. Generate a new key, have an agent prepare the pull request that puts its public half in `desktop/src-tauri/tauri.release.conf.json`, merge it, replace `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` as described under "Key storage", release, and ask users to download the DMG.

**A leaked update key.** Replacing the secret does not stop installed apps from trusting the old key. An archive signed with it reaches an app only through a release on this repository. Do these steps in order:

1. Check the repository's releases, and the GitHub account's sessions and tokens.
2. Generate a new key into a new file, and leave the two secrets unchanged.
3. Have an agent prepare a pull request that puts the new public key in `desktop/src-tauri/tauri.release.conf.json`, commits the old key's `.pub` file, taken from that file's previous value, and changes `.github/workflows/release.yml` to pass the `.pub` file to `scripts/verify-update-signature.sh` with `--pubkey`. Merge it.
4. Run a release. It is signed with the old key and carries the new public key, so installed apps accept it and then trust only the new key.
5. Replace `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` with the new key.
6. Have an agent prepare a pull request that removes `--pubkey` and the `.pub` file. Merge it. Later releases are signed with the new key.

An app that never installs the release of step 4 cannot verify a later release, so its user has to download the DMG.

**A leaked certificate key.** Create a new Developer ID Application certificate, replace `APPLE_CERTIFICATE` and `APPLE_CERTIFICATE_PASSWORD`, publish a release signed with it, and then revoke the old certificate in the Apple Developer account.

**A leaked or lost app-specific password.** Revoke it in the Apple ID account, create a new one labeled "Switchboard notarization", and replace `APPLE_PASSWORD`. Notarization from the Mac uses the same password, so also enter the new one wherever your Mac stores it for `make release-build`.

## Key storage

| Key or password                                              | Where it is kept                                                                                                                                                  |
| ------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The Developer ID Application certificate and its private key | The login keychain on the maintainer's Mac, and as a password-protected `.p12` file in the password manager. GitHub holds the `.p12` file as `APPLE_CERTIFICATE`. |
| The `.p12` file's password                                   | The password manager, and GitHub as `APPLE_CERTIFICATE_PASSWORD`.                                                                                                 |
| The app-specific password "Switchboard notarization"         | The password manager, the maintainer's Mac for `make release-build`, and GitHub as `APPLE_PASSWORD`.                                                              |
| The update key's private file                                | `~/.tauri/switchboard-updater.key` on the maintainer's Mac, the password manager, and GitHub as `TAURI_SIGNING_PRIVATE_KEY`.                                      |
| The update key's password                                    | The password manager, and GitHub as `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.                                                                                         |

GitHub keeps these as secrets of the repository's `release` environment, beside the variables `APPLE_SIGNING_IDENTITY` and `APPLE_TEAM_ID`. `scripts/setup-release-environment.sh` created them. To replace one secret, run this from the repository's root in a terminal where `gh` is signed in to the account that administers the repository:

```sh
gh secret set APPLE_PASSWORD --env release --repo shane-kercheval/switchboard
```

`gh` asks for the value without showing it. To replace `TAURI_SIGNING_PRIVATE_KEY` with a key file, add `< <path of the private key file>` to the command. To replace `APPLE_CERTIFICATE`, pipe the `.p12` file as base64 on one line: `base64 < <path of the .p12 file> | tr -d '\n' | gh secret set APPLE_CERTIFICATE --env release --repo shane-kercheval/switchboard`.
