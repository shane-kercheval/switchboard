//! A one-time file that brings the window to the front after an update
//! restart. `AppHandle::request_restart` relaunches a bundled app with
//! `open -n -g`, which starts it without bringing it to the front, so an
//! update writes the marker just before it asks for the restart, and a
//! startup that finds the marker deletes it and asks Launch Services to open
//! its own bundle, because an `open` of a running app's bundle brings that app
//! to the front.
//!
//! A marker left behind by a restart that never happened only brings the
//! window to the front at the next launch, which a launch from Finder or the
//! Dock does anyway.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::AfterShutdown;

const FILE_NAME: &str = "update-restart";

pub(crate) fn path(config_dir: &Path) -> PathBuf {
    config_dir.join(FILE_NAME)
}

/// The last step of an orderly shutdown: `exit` for Quit, or the marker and
/// then `restart` for an update. A marker that cannot be written is logged and
/// the restart goes ahead, with the window opening behind other windows.
pub(crate) fn end_process(
    after: AfterShutdown,
    marker: Option<&Path>,
    exit: impl FnOnce(),
    restart: impl FnOnce(),
) {
    match after {
        AfterShutdown::Exit => exit(),
        AfterShutdown::Restart => {
            if let Some(marker) = marker {
                write(marker);
            }
            restart();
        }
    }
}

fn write(marker: &Path) {
    if let Err(error) = std::fs::write(marker, b"") {
        tracing::warn!(
            path = %marker.display(),
            %error,
            "could not write the update restart marker, so the window may open behind other windows"
        );
    }
}

/// At startup, after the window is shown: if the marker is there, delete it
/// and call `open_bundle` with the bundle that holds `executable`. Outside a
/// bundle, as under `make dev`, nothing is opened.
pub(crate) fn bring_forward_after_update(
    marker: Option<&Path>,
    executable: Option<&Path>,
    open_bundle: impl FnOnce(&Path),
) {
    if take(marker)
        && let Some(bundle) = executable.and_then(bundle_of)
    {
        open_bundle(bundle);
    }
}

/// The `.app` bundle that holds `executable`, which macOS lays out as
/// `<name>.app/Contents/MacOS/<binary>`.
fn bundle_of(executable: &Path) -> Option<&Path> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let in_bundle = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app";
    in_bundle.then_some(bundle)
}

/// Ask Launch Services to open `bundle` without waiting for it. A spawn that
/// fails is logged, and the window stays behind other windows.
pub(crate) fn open_bundle(bundle: &Path) {
    spawn_open(Path::new("/usr/bin/open"), bundle);
}

fn spawn_open(program: &Path, bundle: &Path) {
    let child = Command::new(program)
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        Ok(mut child) => {
            // Reaped on its own thread, so startup does not wait for it.
            if let Err(error) = std::thread::Builder::new()
                .name("open-after-update".to_owned())
                .spawn(move || {
                    let _ = child.wait();
                })
            {
                tracing::warn!(%error, "could not start the thread that waits for `open`");
            }
        }
        Err(error) => tracing::warn!(
            program = %program.display(),
            bundle = %bundle.display(),
            %error,
            "could not open the app after the update, so the window may stay behind other windows"
        ),
    }
}

/// Delete the marker, and return whether this startup follows an update
/// restart. A marker that cannot be deleted still counts, and is logged.
fn take(marker: Option<&Path>) -> bool {
    let Some(marker) = marker else {
        return false;
    };
    match std::fs::remove_file(marker) {
        Ok(()) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => {
            tracing::warn!(path = %marker.display(), %error, "could not delete the update restart marker");
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{
        AfterShutdown, bring_forward_after_update, bundle_of, end_process, path, spawn_open, take,
    };

    /// Everything logged while `run` runs.
    fn logs_of(run: impl FnOnce()) -> String {
        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let capture = Capture::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        let bytes = capture
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        String::from_utf8(bytes).unwrap()
    }

    /// Which of `exit` and `restart` `end_process` called, and whether the
    /// marker existed when `restart` was called.
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Ended {
        exited: bool,
        restarted: bool,
        marker_at_restart: bool,
    }

    fn end(after: AfterShutdown, marker: &std::path::Path) -> Ended {
        let ended = RefCell::new(Ended::default());
        end_process(
            after,
            Some(marker),
            || ended.borrow_mut().exited = true,
            || {
                let mut ended = ended.borrow_mut();
                ended.restarted = true;
                ended.marker_at_restart = marker.exists();
            },
        );
        ended.into_inner()
    }

    #[test]
    fn quit_exits_and_writes_no_marker() {
        let dir = tempfile::tempdir().unwrap();
        let marker = path(dir.path());

        let ended = end(AfterShutdown::Exit, &marker);

        assert_eq!(
            ended,
            Ended {
                exited: true,
                ..Ended::default()
            }
        );
        assert!(!marker.exists());
    }

    #[test]
    fn an_update_writes_the_marker_before_it_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let marker = path(dir.path());

        let ended = end(AfterShutdown::Restart, &marker);

        assert_eq!(
            ended,
            Ended {
                restarted: true,
                marker_at_restart: true,
                ..Ended::default()
            }
        );
    }

    #[test]
    fn an_update_restarts_when_the_marker_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("missing-directory").join("update-restart");

        let mut ended = Ended::default();
        let logs = logs_of(|| ended = end(AfterShutdown::Restart, &marker));

        assert!(ended.restarted);
        assert!(
            logs.contains("could not write the update restart marker"),
            "{logs}"
        );
    }

    #[test]
    fn a_startup_after_an_update_takes_the_marker_once() {
        let dir = tempfile::tempdir().unwrap();
        let marker = path(dir.path());
        end(AfterShutdown::Restart, &marker);

        assert!(take(Some(&marker)));
        assert!(!marker.exists());
        assert!(!take(Some(&marker)));
    }

    #[test]
    fn a_startup_without_the_marker_reports_nothing() {
        let dir = tempfile::tempdir().unwrap();

        let logs = logs_of(|| {
            assert!(!take(Some(&path(dir.path()))));
            assert!(!take(None));
        });

        assert_eq!(logs, "");
    }

    #[test]
    fn a_marker_that_cannot_be_deleted_is_logged_and_still_reported() {
        let dir = tempfile::tempdir().unwrap();
        // `remove_file` fails on a directory.
        let marker = path(dir.path());
        std::fs::create_dir(&marker).unwrap();

        let mut taken = false;
        let logs = logs_of(|| taken = take(Some(&marker)));

        assert!(taken);
        assert!(
            logs.contains("could not delete the update restart marker"),
            "{logs}"
        );
    }

    /// The bundles `bring_forward_after_update` asked to open.
    fn opened_after_startup(marker: &Path, executable: Option<&Path>) -> Vec<String> {
        let mut opened = Vec::new();
        bring_forward_after_update(Some(marker), executable, |bundle| {
            opened.push(bundle.display().to_string());
        });
        opened
    }

    const IN_BUNDLE: &str = "/Applications/Switchboard.app/Contents/MacOS/switchboard-app";

    #[test]
    fn the_bundle_is_the_app_that_holds_the_executable() {
        assert_eq!(
            bundle_of(Path::new(IN_BUNDLE)),
            Some(Path::new("/Applications/Switchboard.app"))
        );
        assert_eq!(
            bundle_of(Path::new(
                "/Users/me/Applications/Switchboard (debug).app/Contents/MacOS/switchboard-app"
            )),
            Some(Path::new("/Users/me/Applications/Switchboard (debug).app"))
        );
    }

    #[test]
    fn an_executable_outside_a_bundle_has_none() {
        for executable in [
            "/repo/target/debug/switchboard-app",
            "/repo/Contents/MacOS/switchboard-app",
            "/Applications/Switchboard.app/Contents/Resources/switchboard-app",
            "/Applications/Switchboard.app/MacOS/switchboard-app",
            "/Applications/Switchboard.app/Resources/MacOS/switchboard-app",
            "switchboard-app",
        ] {
            assert_eq!(bundle_of(Path::new(executable)), None, "{executable}");
        }
    }

    #[test]
    fn a_startup_after_an_update_opens_its_bundle_and_takes_the_marker() {
        let dir = tempfile::tempdir().unwrap();
        let marker = path(dir.path());
        end(AfterShutdown::Restart, &marker);

        let opened = opened_after_startup(&marker, Some(Path::new(IN_BUNDLE)));

        assert_eq!(opened, ["/Applications/Switchboard.app"]);
        assert!(!marker.exists());
    }

    #[test]
    fn a_startup_after_an_update_outside_a_bundle_opens_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let marker = path(dir.path());
        end(AfterShutdown::Restart, &marker);

        let opened = opened_after_startup(
            &marker,
            Some(Path::new("/repo/target/debug/switchboard-app")),
        );

        assert!(opened.is_empty());
        assert!(!marker.exists());
        assert!(opened_after_startup(&marker, None).is_empty());
    }

    #[test]
    fn a_startup_without_the_marker_opens_nothing() {
        let dir = tempfile::tempdir().unwrap();

        let opened = opened_after_startup(&path(dir.path()), Some(Path::new(IN_BUNDLE)));

        assert!(opened.is_empty());
    }

    #[test]
    fn an_open_that_cannot_start_is_logged() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-program");

        let logs = logs_of(|| spawn_open(&missing, Path::new("/Applications/Switchboard.app")));

        assert!(
            logs.contains("could not open the app after the update"),
            "{logs}"
        );
    }

    #[test]
    fn open_is_given_only_the_bundle_path() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("fake-open");
        fs::write(
            &program,
            r#"#!/bin/sh
root=$(/usr/bin/dirname "$0")
printf '%s\n' "$#" "$@" > "$root/args.partial"
/bin/mv "$root/args.partial" "$root/args"
"#,
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let bundle = dir.path().join("Switchboard (debug).app");

        let logs = logs_of(|| spawn_open(&program, &bundle));
        assert_eq!(logs, "", "the program did not start");

        let args = dir.path().join("args");
        let deadline = Instant::now() + Duration::from_secs(10);
        let written = loop {
            if let Ok(written) = fs::read_to_string(&args) {
                break written;
            }
            assert!(Instant::now() < deadline, "the program wrote no arguments");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(written, format!("1\n{}\n", bundle.display()));
    }
}
