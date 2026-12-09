// Every word the Update button and the Settings row show, so a change to the
// wording touches this file and no test.

const RELEASES_URL = "https://github.com/shane-kercheval/switchboard/releases";

export const UPDATE_LINKS = {
  /// The release's page, whose notes say what changed. Release tags are
  /// `v<version>`.
  release: (version: string): string => `${RELEASES_URL}/tag/v${version}`,
  latest: `${RELEASES_URL}/latest`,
};

export const UPDATE_COPY = {
  button: {
    label: "Update Switchboard",
    ready: (version: string): string => `Update to ${version} and restart`,
    activeWork: (version: string): string =>
      `Version ${version} is ready. Switchboard can update once no agent or workflow is running.`,
    installFailed: (error: string): string => `${error} Click to try again.`,
    installing: (version: string): string => `Installing ${version}…`,
    reinstallNeeded: "The update could not be installed. Click to see what to do.",
  },
  settings: {
    heading: "Updates",
    runningVersion: (version: string): string => `Switchboard ${version}`,
    builtFromSource:
      "This copy was built from source. To update it, pull the latest changes and build it again.",
    notCheckedYet: "Switchboard has not checked for updates yet.",
    upToDate: "Switchboard is up to date.",
    lastChecked: (when: string): string => `Last checked ${when}.`,
    checking: "Checking for updates…",
    downloading: (version: string): string => `Downloading version ${version}…`,
    checkFailed: "Switchboard could not check for updates. It tries again every six hours.",
    downloadFailed: "Switchboard could not download the update. It tries again every six hours.",
    ready: (version: string): string => `Version ${version} is ready to install.`,
    installFailedCauses:
      "The update did not install. Usually Switchboard is not in the Applications folder, or the administrator password prompt was cancelled.",
    installing: (version: string): string => `Installing version ${version}…`,
    reinstallNeeded:
      "The update could not be installed, and this copy of Switchboard may be damaged. Download Switchboard again before you quit.",
    checkForUpdates: "Check for updates",
    whatsNew: "What's new",
    downloadLatest: "Download the latest release",
  },
};
