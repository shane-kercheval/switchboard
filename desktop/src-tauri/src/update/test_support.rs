//! A scripted update source. Each check waits for the next result the test
//! sends, and each release's download waits for the next archive, so a test
//! holds a check or download open by sending nothing.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;

use super::{InstallFailure, Release, UpdateEvent, UpdateSource, UpdateState, Updates, lock};

type Checked = Result<Option<Arc<dyn Release>>, String>;
type Downloaded = Result<Vec<u8>, String>;

pub(crate) fn ready(version: &str) -> UpdateState {
    UpdateState::Ready {
        version: version.to_owned(),
        install_error: None,
    }
}

struct ScriptedSource {
    checks: tokio::sync::Mutex<mpsc::UnboundedReceiver<Checked>>,
    started: AtomicUsize,
}

#[async_trait]
impl UpdateSource for ScriptedSource {
    async fn check(&self) -> Checked {
        self.started.fetch_add(1, Ordering::SeqCst);
        match self.checks.lock().await.recv().await {
            Some(checked) => checked,
            None => std::future::pending().await,
        }
    }
}

pub(crate) enum Install {
    Succeeds,
    Fails(InstallFailure),
    Panics,
    /// Blocks its thread until the test sends, then succeeds.
    WaitsFor(std::sync::mpsc::Receiver<()>),
}

pub(crate) struct FakeRelease {
    version: String,
    downloads: tokio::sync::Mutex<mpsc::UnboundedReceiver<Downloaded>>,
    downloads_started: AtomicUsize,
    install: Mutex<Install>,
    /// The archive of every install attempt.
    installs: Mutex<Vec<Vec<u8>>>,
}

impl FakeRelease {
    /// A release whose downloads wait for what the test sends.
    pub(crate) fn new(version: &str) -> (Arc<Self>, mpsc::UnboundedSender<Downloaded>) {
        let (send, receive) = mpsc::unbounded_channel();
        let release = Arc::new(Self {
            version: version.to_owned(),
            downloads: tokio::sync::Mutex::new(receive),
            downloads_started: AtomicUsize::new(0),
            install: Mutex::new(Install::Succeeds),
            installs: Mutex::new(Vec::new()),
        });
        (release, send)
    }

    /// A release whose first download returns `archive` at once.
    pub(crate) fn downloaded(version: &str, archive: &[u8]) -> Arc<Self> {
        let (release, downloads) = Self::new(version);
        downloads.send(Ok(archive.to_vec())).unwrap();
        release
    }

    pub(crate) fn set_install(&self, install: Install) {
        *lock(&self.install) = install;
    }

    pub(crate) fn downloads_started(&self) -> usize {
        self.downloads_started.load(Ordering::SeqCst)
    }

    pub(crate) fn installs(&self) -> Vec<Vec<u8>> {
        lock(&self.installs).clone()
    }
}

#[async_trait]
impl Release for FakeRelease {
    fn version(&self) -> &str {
        &self.version
    }

    async fn download(&self) -> Downloaded {
        self.downloads_started.fetch_add(1, Ordering::SeqCst);
        match self.downloads.lock().await.recv().await {
            Some(downloaded) => downloaded,
            None => std::future::pending().await,
        }
    }

    fn install(&self, archive: &[u8]) -> Result<(), InstallFailure> {
        lock(&self.installs).push(archive.to_vec());
        match &*lock(&self.install) {
            Install::Succeeds => Ok(()),
            Install::Fails(failure) => Err(failure.clone()),
            Install::Panics => panic!("the fake install panicked"),
            Install::WaitsFor(release) => {
                release.recv().unwrap();
                Ok(())
            }
        }
    }
}

/// An [`Updates`] over a scripted source, recording every event it emits.
pub(crate) struct Rig {
    pub(crate) updates: Updates,
    source: Arc<ScriptedSource>,
    checks: mpsc::UnboundedSender<Checked>,
    events: Arc<Mutex<Vec<UpdateEvent>>>,
}

impl Rig {
    pub(crate) fn new() -> Self {
        Self::observed(|_| {})
    }

    /// A rig that also passes each event to `observer` as it is emitted, so a
    /// test can read other state at that moment.
    pub(crate) fn observed(observer: impl Fn(&UpdateEvent) + Send + Sync + 'static) -> Self {
        let (checks, receive) = mpsc::unbounded_channel();
        let source = Arc::new(ScriptedSource {
            checks: tokio::sync::Mutex::new(receive),
            started: AtomicUsize::new(0),
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&events);
        let updates = Updates::new(
            Some(Arc::clone(&source) as Arc<dyn UpdateSource>),
            "1.0.0".to_owned(),
            move |event: &UpdateEvent| {
                lock(&recorded).push(event.clone());
                observer(event);
            },
        );
        Self {
            updates,
            source,
            checks,
            events,
        }
    }

    pub(crate) fn offer(&self, release: &Arc<FakeRelease>) {
        let release = Arc::clone(release) as Arc<dyn Release>;
        self.checks.send(Ok(Some(release))).unwrap();
    }

    pub(crate) fn offer_nothing(&self) {
        self.checks.send(Ok(None)).unwrap();
    }

    pub(crate) fn fail_check(&self, message: &str) {
        self.checks.send(Err(message.to_owned())).unwrap();
    }

    pub(crate) fn checks_started(&self) -> usize {
        self.source.started.load(Ordering::SeqCst)
    }

    pub(crate) fn state(&self) -> UpdateState {
        self.updates.snapshot().state
    }

    pub(crate) fn events(&self) -> Vec<UpdateEvent> {
        lock(&self.events).clone()
    }

    /// Check, download `archive` for `version`, and end in `ready`.
    pub(crate) async fn hold(&self, version: &str) -> Arc<FakeRelease> {
        let release = FakeRelease::downloaded(version, b"archive");
        self.offer(&release);
        self.updates.check().await;
        assert_eq!(self.state(), ready(version));
        release
    }
}

/// Poll until `condition` holds, for at most five seconds of real time.
pub(crate) async fn until(what: &str, condition: impl Fn() -> bool) {
    for _ in 0..5000 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("timed out waiting until {what}");
}
