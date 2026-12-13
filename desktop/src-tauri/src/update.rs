//! The app's update state. [`Updates`] checks for a newer release shortly
//! after launch, every hour, and on request; downloads and verifies it;
//! holds it in memory; and installs it when the user clicks Update.
//!
//! Every change is emitted as [`UPDATE_STATE_CHANGED_EVENT`] with a sequence
//! number. Events are sent after the state's lock is released, so two of them
//! can arrive out of order, and the window keeps whichever of an event and a
//! `get_update_state` reply has the higher number.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;
use tauri_plugin_updater::UpdaterExt as _;

use crate::lifecycle::{IntakeClosed, QuitCoordinator, WorkIntake};

pub const UPDATE_STATE_CHANGED_EVENT: &str = "update_state_changed";

// Under the 30 seconds `scripts/check-launch.sh` runs a release build, so a
// crash in the first check fails the release workflow's launch check.
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_hours(1);
// The plugin sets no timeout, so without these a request that never returns
// would stop every later check.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(10);

const ACTIVE_WORK: &str = "Switchboard can update once all agents and workflows are finished.";
const NOTHING_TO_INSTALL: &str = "No downloaded update is ready to install.";
const QUIT_IN_PROGRESS: &str = "Switchboard is quitting or already installing an update.";
const DID_NOT_FINISH: &str = "The update did not finish installing.";

/// Finds the newest release. The production implementation wraps
/// `tauri_plugin_updater`.
#[async_trait]
pub trait UpdateSource: Send + Sync {
    /// The newest release, or `None` when it is not newer than the running app.
    async fn check(&self) -> Result<Option<Arc<dyn Release>>, String>;
}

/// A release that a check found.
#[async_trait]
pub trait Release: Send + Sync {
    fn version(&self) -> &str;

    /// Download the update archive and verify its signature.
    async fn download(&self) -> Result<Vec<u8>, String>;

    /// Replace the installed app with the archive. Blocks, and on macOS can
    /// wait for the main thread to show the administrator password prompt, so
    /// it must not run on the main thread.
    fn install(&self, archive: &[u8]) -> Result<(), InstallFailure>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallFailure {
    /// The installed app is unchanged.
    Failed(String),
    /// The install failed and the previous app could not be moved back.
    PreviousAppNotRestored(String),
}

impl InstallFailure {
    fn message(&self) -> &str {
        match self {
            Self::Failed(message) | Self::PreviousAppNotRestored(message) => message,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum UpdateState {
    /// A source build, which never checks.
    Unavailable,
    /// No newer release is known.
    Idle {
        last_checked: Option<DateTime<Utc>>,
    },
    Checking,
    Downloading {
        version: String,
    },
    /// A check or download failed with no update held.
    Failed {
        stage: FailedStage,
        message: String,
    },
    /// A verified archive is held in memory.
    Ready {
        version: String,
        install_error: Option<String>,
    },
    Installing {
        version: String,
    },
    /// An install failed and the plugin could not put the old app back.
    ReinstallNeeded {
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedStage {
    Check,
    Download,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateEvent {
    pub seq: u64,
    pub state: UpdateState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateSnapshot {
    pub seq: u64,
    pub state: UpdateState,
    pub running_version: String,
}

/// Why `install_update` did not install. The window chooses what to show from
/// `type`, never from `message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum InstallError {
    ActiveWork { message: String },
    NotReady { message: String },
    InstallFailed { message: String },
}

impl InstallError {
    fn active_work() -> Self {
        Self::ActiveWork {
            message: ACTIVE_WORK.to_owned(),
        }
    }

    fn not_ready(message: &str) -> Self {
        Self::NotReady {
            message: message.to_owned(),
        }
    }
}

/// The app's one update state. Cloning shares it.
#[derive(Clone)]
pub struct Updates(Arc<Shared>);

struct Shared {
    /// `None` in a source build.
    source: Option<Arc<dyn UpdateSource>>,
    running_version: String,
    emit: Box<dyn Fn(&UpdateEvent) + Send + Sync>,
    inner: Mutex<Inner>,
}

struct Inner {
    state: UpdateState,
    seq: u64,
    /// Present exactly while the state is `ready` or `installing`.
    held: Option<Held>,
    /// A check or its download is running.
    in_flight: bool,
    /// Advanced when an install starts, so that a check or download that
    /// began earlier is ignored when it finishes.
    generation: u64,
}

/// A release and its verified archive, handed to the install.
type HeldRelease = (Arc<dyn Release>, Arc<[u8]>);

struct Held {
    release: Arc<dyn Release>,
    version: semver::Version,
    archive: Arc<[u8]>,
}

impl Inner {
    fn set(&mut self, state: UpdateState) {
        if self.state != state {
            self.state = state;
            self.seq += 1;
        }
    }

    /// A failure while an update is held leaves that update offered.
    fn fail_unless_held(&mut self, stage: FailedStage, message: String) {
        if self.held.is_none() {
            self.set(UpdateState::Failed { stage, message });
        }
    }
}

impl Updates {
    pub fn new(
        source: Option<Arc<dyn UpdateSource>>,
        running_version: String,
        emit: impl Fn(&UpdateEvent) + Send + Sync + 'static,
    ) -> Self {
        let state = if source.is_some() {
            UpdateState::Idle { last_checked: None }
        } else {
            UpdateState::Unavailable
        };
        Self(Arc::new(Shared {
            source,
            running_version,
            emit: Box::new(emit),
            inner: Mutex::new(Inner {
                state,
                seq: 0,
                held: None,
                in_flight: false,
                generation: 0,
            }),
        }))
    }

    pub fn snapshot(&self) -> UpdateSnapshot {
        let inner = lock(&self.0.inner);
        UpdateSnapshot {
            seq: inner.seq,
            state: inner.state.clone(),
            running_version: self.0.running_version.clone(),
        }
    }

    /// Check for a newer release and download it. Does nothing in a source
    /// build, while another check or download runs, or while an install runs
    /// or needs a reinstall.
    ///
    /// Callers must let it run to the end: dropped partway, it leaves the
    /// in-flight flag set, and every later check does nothing.
    pub async fn check(&self) {
        let Some(source) = self.0.source.clone() else {
            return;
        };
        let Some(generation) = self.start_check() else {
            return;
        };
        let checked = tokio::time::timeout(CHECK_TIMEOUT, source.check())
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "The check for updates did not finish within {} seconds.",
                    CHECK_TIMEOUT.as_secs()
                ))
            });
        let Some((release, version)) = self.finish_check(generation, checked) else {
            return;
        };
        if !self.start_download(generation, &version) {
            return;
        }
        let downloaded = tokio::time::timeout(DOWNLOAD_TIMEOUT, release.download())
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "The download did not finish within {} minutes.",
                    DOWNLOAD_TIMEOUT.as_secs() / 60
                ))
            });
        self.finish(generation, |inner| match downloaded {
            Ok(archive) => {
                inner.set(UpdateState::Ready {
                    version: version.to_string(),
                    install_error: None,
                });
                inner.held = Some(Held {
                    release,
                    version,
                    archive: archive.into(),
                });
            }
            Err(message) => inner.fail_unless_held(FailedStage::Download, message),
        });
    }

    /// Mark a check as running and return its generation, or `None` when one
    /// may not start now.
    fn start_check(&self) -> Option<u64> {
        self.change(|inner| {
            let can_start = matches!(
                inner.state,
                UpdateState::Idle { .. } | UpdateState::Failed { .. } | UpdateState::Ready { .. }
            );
            if !can_start || inner.in_flight {
                return None;
            }
            inner.in_flight = true;
            if inner.held.is_none() {
                inner.set(UpdateState::Checking);
            }
            Some(inner.generation)
        })
    }

    /// Apply a check's result, and return the release it offered.
    fn finish_check(
        &self,
        generation: u64,
        checked: Result<Option<Arc<dyn Release>>, String>,
    ) -> Option<(Arc<dyn Release>, semver::Version)> {
        let offered = checked.and_then(|release| {
            release
                .map(|release| match semver::Version::parse(release.version()) {
                    Ok(version) => Ok((release, version)),
                    Err(error) => Err(format!(
                        "The newest release's version \"{}\" is not a version number: {error}",
                        release.version()
                    )),
                })
                .transpose()
        });
        match offered {
            Ok(Some(offered)) => Some(offered),
            Ok(None) => {
                self.finish(generation, |inner| {
                    inner.held = None;
                    inner.set(UpdateState::Idle {
                        last_checked: Some(Utc::now()),
                    });
                });
                None
            }
            Err(message) => {
                self.finish(generation, |inner| {
                    inner.fail_unless_held(FailedStage::Check, message);
                });
                None
            }
        }
    }

    /// Decide whether to download `version`, given what is held.
    fn start_download(&self, generation: u64, version: &semver::Version) -> bool {
        self.change(|inner| {
            if inner.generation != generation {
                return false;
            }
            let held = inner.held.as_ref().map(|held| &held.version);
            match held {
                Some(held) if held == version => {
                    inner.in_flight = false;
                    false
                }
                // The held update stays offered until the newer one downloads.
                Some(held) if held < version => true,
                // Nothing held, or a lower version: a deleted release is
                // withdrawn from an app that downloaded it.
                _ => {
                    inner.held = None;
                    inner.set(UpdateState::Downloading {
                        version: version.to_string(),
                    });
                    true
                }
            }
        })
    }

    /// Apply the result of a check or download, unless an install has started
    /// since it began.
    fn finish(&self, generation: u64, apply: impl FnOnce(&mut Inner)) {
        self.change(|inner| {
            if inner.generation == generation {
                inner.in_flight = false;
                apply(inner);
            }
        });
    }

    fn is_ready(&self) -> bool {
        matches!(lock(&self.0.inner).state, UpdateState::Ready { .. })
    }

    /// Move to `installing` and return the held release, discarding any check
    /// or download in flight.
    fn begin_install(&self) -> Option<HeldRelease> {
        self.change(|inner| {
            let UpdateState::Ready { version, .. } = &inner.state else {
                return None;
            };
            let version = version.clone();
            let held = inner.held.as_ref()?;
            let release = (Arc::clone(&held.release), Arc::clone(&held.archive));
            inner.generation += 1;
            inner.in_flight = false;
            inner.set(UpdateState::Installing { version });
            Some(release)
        })
    }

    /// Leave `installing` after an install that did not succeed.
    fn install_failed(&self, failure: InstallFailure) {
        self.change(|inner| {
            let UpdateState::Installing { version } = &inner.state else {
                return;
            };
            let next = match failure {
                InstallFailure::Failed(message) => UpdateState::Ready {
                    version: version.clone(),
                    install_error: Some(message),
                },
                InstallFailure::PreviousAppNotRestored(message) => {
                    inner.held = None;
                    UpdateState::ReinstallNeeded { message }
                }
            };
            inner.set(next);
        });
    }

    /// Run `apply` under the lock, then emit the state if `apply` changed it.
    fn change<R>(&self, apply: impl FnOnce(&mut Inner) -> R) -> R {
        let (result, event) = {
            let mut inner = lock(&self.0.inner);
            let seq = inner.seq;
            let result = apply(&mut inner);
            let event = (inner.seq != seq).then(|| UpdateEvent {
                seq: inner.seq,
                state: inner.state.clone(),
            });
            (result, event)
        };
        if let Some(event) = event {
            (self.0.emit)(&event);
        }
        result
    }
}

/// Start the scheduled checks, unless this is a source build.
pub fn spawn_schedule(updates: &Updates) -> Option<tauri::async_runtime::JoinHandle<()>> {
    updates
        .0
        .source
        .is_some()
        .then(|| tauri::async_runtime::spawn(run_schedule(updates.clone())))
}

async fn run_schedule(updates: Updates) {
    tokio::time::sleep(FIRST_CHECK_DELAY).await;
    let mut ticks = tokio::time::interval(CHECK_INTERVAL);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        updates.check().await;
    }
}

/// Install the held update. On success the coordinator is shutting down and
/// work intake stays closed, so the caller runs the orderly shutdown and
/// restarts. On every other exit, including a dropped future, the state leaves
/// `installing`, work intake reopens, and Quit works again.
pub async fn install_update_impl<F, Fut>(
    updates: &Updates,
    coordinator: &QuitCoordinator,
    intake: &WorkIntake,
    mut has_active_work: F,
) -> Result<(), InstallError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    if !updates.is_ready() {
        return Err(InstallError::not_ready(NOTHING_TO_INSTALL));
    }
    if !coordinator.begin() {
        return Err(InstallError::not_ready(QUIT_IN_PROGRESS));
    }
    let mut guard = InstallGuard {
        updates,
        intake,
        coordinator,
        armed: true,
    };
    // While intake is open, so work that was already running is never refused.
    if has_active_work().await {
        return Err(InstallError::active_work());
    }
    intake.close(IntakeClosed::Updating);
    // Finds a turn that passed preflight after the first check asked its agent.
    if has_active_work().await {
        return Err(InstallError::active_work());
    }
    let Some((release, archive)) = updates.begin_install() else {
        return Err(InstallError::not_ready(NOTHING_TO_INSTALL));
    };
    match tauri::async_runtime::spawn_blocking(move || release.install(&archive)).await {
        Ok(Ok(())) => guard.armed = false,
        Ok(Err(failure)) => {
            let message = failure.message().to_owned();
            updates.install_failed(failure);
            return Err(InstallError::InstallFailed { message });
        }
        Err(error) => {
            tracing::error!(%error, "the update's install task did not finish");
            return Err(InstallError::InstallFailed {
                message: DID_NOT_FINISH.to_owned(),
            });
        }
    }
    if !coordinator.begin_shutdown() {
        tracing::error!("the update installed, but the quit coordinator refused to shut down");
    }
    Ok(())
}

/// Undoes an install that did not succeed.
struct InstallGuard<'a> {
    updates: &'a Updates,
    intake: &'a WorkIntake,
    coordinator: &'a QuitCoordinator,
    armed: bool,
}

impl Drop for InstallGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.updates
            .install_failed(InstallFailure::Failed(DID_NOT_FINISH.to_owned()));
        self.intake.reopen_after_update();
        // Last: once the coordinator is released a second install can start,
        // and this guard must not reset what that install sets.
        self.coordinator.cancel();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The update source for this build: the development fake when a debug build
/// asks for one, the plugin when the build's config has an updater entry, and
/// otherwise none, which makes the state `unavailable`.
pub fn source_for(app: &tauri::App) -> tauri::Result<Option<Arc<dyn UpdateSource>>> {
    #[cfg(debug_assertions)]
    if let Ok(value) = std::env::var(FAKE_UPDATE_VAR) {
        return Ok(dev_fake(&value, &app.package_info().version));
    }
    if !updater_configured(app.config()) {
        return Ok(None);
    }
    app.handle()
        .plugin(tauri_plugin_updater::Builder::new().build())?;
    Ok(Some(Arc::new(PluginSource(app.handle().clone()))))
}

/// The plugin fails to initialize without its config entry, whose public key
/// is required, so only a build that has the entry may register it.
fn updater_configured(config: &tauri::Config) -> bool {
    config.plugins.0.contains_key("updater")
}

struct PluginSource(tauri::AppHandle);

#[async_trait]
impl UpdateSource for PluginSource {
    async fn check(&self) -> Result<Option<Arc<dyn Release>>, String> {
        let updater = self.0.updater().map_err(|error| error.to_string())?;
        let update = updater.check().await.map_err(|error| error.to_string())?;
        Ok(update.map(|update| Arc::new(PluginRelease(update)) as Arc<dyn Release>))
    }
}

struct PluginRelease(tauri_plugin_updater::Update);

#[async_trait]
impl Release for PluginRelease {
    fn version(&self) -> &str {
        &self.0.version
    }

    async fn download(&self) -> Result<Vec<u8>, String> {
        self.0
            .download(|_, _| {}, || {})
            .await
            .map_err(|error| error.to_string())
    }

    fn install(&self, archive: &[u8]) -> Result<(), InstallFailure> {
        self.0.install(archive).map_err(|error| match error {
            tauri_plugin_updater::Error::PreviousAppNotRestored(_) => {
                InstallFailure::PreviousAppNotRestored(error.to_string())
            }
            other => InstallFailure::Failed(other.to_string()),
        })
    }
}

/// Set in a debug build to see the update UI without a release: `ready`
/// installs successfully, `failed` fails the install, and `reinstall` fails it
/// without restoring the old app. Release builds do not read it.
#[cfg(debug_assertions)]
pub const FAKE_UPDATE_VAR: &str = "SWITCHBOARD_FAKE_UPDATE";

#[cfg(debug_assertions)]
fn dev_fake(value: &str, running_version: &semver::Version) -> Option<Arc<dyn UpdateSource>> {
    let install = match value {
        "ready" => Ok(()),
        "failed" => Err(InstallFailure::Failed(format!(
            "The fake update's install failed, because {FAKE_UPDATE_VAR} is \"failed\"."
        ))),
        "reinstall" => Err(InstallFailure::PreviousAppNotRestored(format!(
            "The fake update could not restore the previous app, because {FAKE_UPDATE_VAR} is \"reinstall\"."
        ))),
        other => {
            tracing::warn!(
                value = other,
                "{FAKE_UPDATE_VAR} is not ready, failed, or reinstall, so no fake update is offered"
            );
            return None;
        }
    };
    let mut version = running_version.clone();
    version.patch += 1;
    Some(Arc::new(DevFake {
        version: version.to_string(),
        install,
    }))
}

/// Offers one release newer than the running app on every check. Its install
/// changes nothing on disk.
#[cfg(debug_assertions)]
#[derive(Clone)]
struct DevFake {
    version: String,
    install: Result<(), InstallFailure>,
}

#[cfg(debug_assertions)]
#[async_trait]
impl UpdateSource for DevFake {
    async fn check(&self) -> Result<Option<Arc<dyn Release>>, String> {
        Ok(Some(Arc::new(self.clone())))
    }
}

#[cfg(debug_assertions)]
#[async_trait]
impl Release for DevFake {
    fn version(&self) -> &str {
        &self.version
    }

    async fn download(&self) -> Result<Vec<u8>, String> {
        Ok(Vec::new())
    }

    fn install(&self, _archive: &[u8]) -> Result<(), InstallFailure> {
        self.install.clone()
    }
}

pub(crate) mod restart_marker;

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;
