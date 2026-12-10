use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::time::Instant;

use super::test_support::{FakeRelease, Install, Rig, ready, until};
use super::*;
use crate::lifecycle::QuitPhase;

/// An active-work check that gives these answers in order.
fn answers<const N: usize>(script: [bool; N]) -> impl FnMut() -> std::future::Ready<bool> {
    let mut script = script.into_iter();
    move || std::future::ready(script.next().expect("an answer for every check"))
}

fn states_after(rig: &Rig, skip: usize) -> Vec<UpdateState> {
    rig.events()
        .into_iter()
        .skip(skip)
        .map(|event| event.state)
        .collect()
}

/// Run a check in its own task, so the test can act while it runs.
fn spawn_check(rig: &Rig) -> tokio::task::JoinHandle<()> {
    let updates = rig.updates.clone();
    tokio::spawn(async move { updates.check().await })
}

async fn returns_at_once(check: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(5), check)
        .await
        .expect("the check returned without waiting");
}

#[tokio::test]
async fn no_newer_release_ends_idle_with_the_check_time() {
    let rig = Rig::new();
    rig.offer_nothing();

    rig.updates.check().await;

    assert!(matches!(
        rig.state(),
        UpdateState::Idle {
            last_checked: Some(_)
        }
    ));
}

#[tokio::test]
async fn a_newer_release_downloads_and_ends_ready() {
    let rig = Rig::new();
    rig.offer(&FakeRelease::downloaded("1.2.0", b"archive"));

    rig.updates.check().await;

    assert_eq!(
        states_after(&rig, 0),
        [
            UpdateState::Checking,
            UpdateState::Downloading {
                version: "1.2.0".to_owned()
            },
            ready("1.2.0"),
        ]
    );
    let seqs: Vec<u64> = rig.events().iter().map(|event| event.seq).collect();
    assert_eq!(seqs, [1, 2, 3]);
    assert_eq!(rig.updates.snapshot().seq, 3);
}

#[tokio::test]
async fn a_failed_check_with_nothing_held_fails_and_the_next_check_retries() {
    let rig = Rig::new();
    rig.fail_check("Could not fetch a valid release JSON from the remote");

    rig.updates.check().await;
    assert_eq!(
        rig.state(),
        UpdateState::Failed {
            stage: FailedStage::Check,
            message: "Could not fetch a valid release JSON from the remote".to_owned(),
        }
    );

    rig.offer_nothing();
    rig.updates.check().await;
    assert!(matches!(rig.state(), UpdateState::Idle { .. }));
    assert_eq!(rig.checks_started(), 2);
}

#[tokio::test]
async fn a_failed_download_with_nothing_held_fails_and_the_next_check_retries() {
    let rig = Rig::new();
    let (release, downloads) = FakeRelease::new("1.2.0");
    downloads.send(Err("connection reset".to_owned())).unwrap();
    rig.offer(&release);

    rig.updates.check().await;
    assert_eq!(
        rig.state(),
        UpdateState::Failed {
            stage: FailedStage::Download,
            message: "connection reset".to_owned(),
        }
    );

    downloads.send(Ok(b"archive".to_vec())).unwrap();
    rig.offer(&release);
    rig.updates.check().await;
    assert_eq!(rig.state(), ready("1.2.0"));
    assert_eq!(rig.checks_started(), 2);
}

#[tokio::test]
async fn a_check_in_ready_for_the_held_version_downloads_nothing() {
    let rig = Rig::new();
    rig.hold("1.2.0").await;
    let events = rig.events().len();
    let (same, _downloads) = FakeRelease::new("1.2.0");
    rig.offer(&same);

    returns_at_once(rig.updates.check()).await;

    assert_eq!(same.downloads_started(), 0);
    assert_eq!(rig.state(), ready("1.2.0"));
    assert_eq!(rig.events().len(), events, "the state never changed");
}

#[tokio::test]
async fn a_newer_version_in_ready_stays_ready_until_its_download_replaces_the_held_one() {
    let rig = Rig::new();
    let held = rig.hold("1.2.0").await;
    let events = rig.events().len();
    let (newer, downloads) = FakeRelease::new("1.3.0");
    rig.offer(&newer);

    let check = spawn_check(&rig);
    until("the newer release downloads", || {
        newer.downloads_started() == 1
    })
    .await;
    assert_eq!(rig.state(), ready("1.2.0"));
    downloads.send(Ok(b"newer".to_vec())).unwrap();
    check.await.unwrap();

    assert_eq!(states_after(&rig, events), [ready("1.3.0")]);
    let installed = install_update_impl(
        &rig.updates,
        &QuitCoordinator::new(),
        &WorkIntake::new(),
        answers([false, false]),
    )
    .await;
    assert_eq!(installed, Ok(()));
    assert_eq!(newer.installs(), [b"newer".to_vec()]);
    assert!(held.installs().is_empty());
}

#[tokio::test]
async fn a_failed_check_or_download_in_ready_keeps_the_held_version() {
    let rig = Rig::new();
    rig.hold("1.2.0").await;
    let events = rig.events().len();

    let (newer, downloads) = FakeRelease::new("1.3.0");
    downloads.send(Err("connection reset".to_owned())).unwrap();
    rig.offer(&newer);
    rig.updates.check().await;
    assert_eq!(rig.state(), ready("1.2.0"));

    rig.fail_check("offline");
    rig.updates.check().await;
    assert_eq!(rig.state(), ready("1.2.0"));
    assert_eq!(rig.events().len(), events, "the state never changed");
}

#[tokio::test]
async fn a_check_in_ready_that_offers_nothing_discards_the_held_update() {
    let rig = Rig::new();
    rig.hold("1.2.0").await;
    rig.offer_nothing();

    rig.updates.check().await;

    assert!(matches!(
        rig.state(),
        UpdateState::Idle {
            last_checked: Some(_)
        }
    ));
    let install = install_update_impl(
        &rig.updates,
        &QuitCoordinator::new(),
        &WorkIntake::new(),
        answers([]),
    )
    .await;
    assert!(matches!(install, Err(InstallError::NotReady { .. })));

    // A release published again is downloaded again.
    rig.offer(&FakeRelease::downloaded("1.2.0", b"again"));
    rig.updates.check().await;
    assert_eq!(rig.state(), ready("1.2.0"));
}

#[tokio::test]
async fn a_lower_version_in_ready_discards_the_held_update_and_downloads_it() {
    let rig = Rig::new();
    rig.hold("1.3.0").await;
    let events = rig.events().len();
    rig.offer(&FakeRelease::downloaded("1.2.0", b"lower"));

    rig.updates.check().await;

    assert_eq!(
        states_after(&rig, events),
        [
            UpdateState::Downloading {
                version: "1.2.0".to_owned()
            },
            ready("1.2.0"),
        ]
    );
}

#[tokio::test]
async fn a_lower_version_that_fails_to_download_leaves_nothing_held() {
    let rig = Rig::new();
    rig.hold("1.3.0").await;
    let (lower, downloads) = FakeRelease::new("1.2.0");
    downloads.send(Err("connection reset".to_owned())).unwrap();
    rig.offer(&lower);

    rig.updates.check().await;

    assert_eq!(
        rig.state(),
        UpdateState::Failed {
            stage: FailedStage::Download,
            message: "connection reset".to_owned(),
        }
    );
}

#[tokio::test]
async fn an_unavailable_build_ignores_every_check_and_schedules_none() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&events);
    let updates = Updates::new(None, "1.0.0".to_owned(), move |event: &UpdateEvent| {
        lock(&recorded).push(event.clone());
    });

    updates.check().await;

    assert_eq!(updates.snapshot().state, UpdateState::Unavailable);
    assert!(lock(&events).is_empty());
    assert!(spawn_schedule(&updates).is_none());
}

#[tokio::test]
async fn a_trigger_while_a_check_or_download_runs_starts_nothing() {
    let rig = Rig::new();
    let check = spawn_check(&rig);
    until("the first check starts", || rig.checks_started() == 1).await;

    returns_at_once(rig.updates.check()).await;
    assert_eq!(rig.checks_started(), 1);

    let (release, downloads) = FakeRelease::new("1.2.0");
    rig.offer(&release);
    until("the download starts", || release.downloads_started() == 1).await;
    returns_at_once(rig.updates.check()).await;
    assert_eq!(rig.checks_started(), 1);

    downloads.send(Ok(b"archive".to_vec())).unwrap();
    check.await.unwrap();
    assert_eq!(rig.state(), ready("1.2.0"));
}

#[tokio::test]
async fn a_trigger_while_a_check_or_download_runs_with_an_update_held_starts_nothing() {
    // The state stays `ready` throughout, so only the running check stops
    // a second one.
    let rig = Rig::new();
    rig.hold("1.2.0").await;
    let check = spawn_check(&rig);
    until("the second check starts", || rig.checks_started() == 2).await;

    returns_at_once(rig.updates.check()).await;
    assert_eq!(rig.checks_started(), 2);

    let (newer, downloads) = FakeRelease::new("1.3.0");
    rig.offer(&newer);
    until("the newer release downloads", || {
        newer.downloads_started() == 1
    })
    .await;
    returns_at_once(rig.updates.check()).await;
    assert_eq!(rig.checks_started(), 2);

    downloads.send(Ok(b"newer".to_vec())).unwrap();
    check.await.unwrap();
    assert_eq!(rig.state(), ready("1.3.0"));
}

#[tokio::test(start_paused = true)]
async fn a_check_that_never_returns_fails_at_its_deadline_and_the_next_trigger_checks_again() {
    let rig = Rig::new();
    let start = Instant::now();

    rig.updates.check().await;

    assert_eq!(start.elapsed(), CHECK_TIMEOUT);
    assert!(matches!(
        rig.state(),
        UpdateState::Failed {
            stage: FailedStage::Check,
            ..
        }
    ));
    rig.offer_nothing();
    rig.updates.check().await;
    assert!(matches!(rig.state(), UpdateState::Idle { .. }));
    assert_eq!(rig.checks_started(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_download_that_never_returns_in_ready_keeps_the_held_version_and_the_next_trigger_checks_again()
 {
    let rig = Rig::new();
    rig.hold("1.2.0").await;
    let (newer, _downloads) = FakeRelease::new("1.3.0");
    rig.offer(&newer);
    let start = Instant::now();

    rig.updates.check().await;

    assert_eq!(start.elapsed(), DOWNLOAD_TIMEOUT);
    assert_eq!(rig.state(), ready("1.2.0"));
    rig.offer(&FakeRelease::downloaded("1.3.0", b"newer"));
    rig.updates.check().await;
    assert_eq!(rig.state(), ready("1.3.0"));
}

#[tokio::test(start_paused = true)]
async fn checks_run_fifteen_seconds_after_launch_and_then_every_six_hours() {
    let rig = Rig::new();
    for _ in 0..3 {
        rig.offer_nothing();
    }
    let schedule = tokio::spawn(run_schedule(rig.updates.clone()));

    tokio::time::sleep(Duration::from_secs(14)).await;
    assert_eq!(rig.checks_started(), 0);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(rig.checks_started(), 1);
    tokio::time::sleep(CHECK_INTERVAL.saturating_sub(Duration::from_secs(2))).await;
    assert_eq!(rig.checks_started(), 1);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(rig.checks_started(), 2);
    schedule.abort();
}

#[test]
fn the_state_and_the_install_error_serialize_with_a_type_tag() {
    let event = UpdateEvent {
        seq: 4,
        state: UpdateState::Ready {
            version: "1.2.0".to_owned(),
            install_error: None,
        },
    };
    assert_eq!(
        serde_json::to_value(&event).unwrap(),
        json!({"seq": 4, "state": {"type": "ready", "version": "1.2.0", "install_error": null}})
    );
    assert_eq!(
        serde_json::to_value(UpdateState::Failed {
            stage: FailedStage::Download,
            message: "offline".to_owned(),
        })
        .unwrap(),
        json!({"type": "failed", "stage": "download", "message": "offline"})
    );
    assert_eq!(
        serde_json::to_value(InstallError::active_work()).unwrap(),
        json!({"type": "active_work", "message": ACTIVE_WORK})
    );
}

#[tokio::test]
async fn install_outside_ready_is_refused() {
    let rig = Rig::new();
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();

    let install = install_update_impl(&rig.updates, &coordinator, &intake, answers([])).await;

    assert!(matches!(install, Err(InstallError::NotReady { .. })));
    assert_eq!(coordinator.phase(), QuitPhase::Running);
    assert_eq!(intake.closed(), None);
}

#[tokio::test]
async fn install_during_a_quit_is_refused_and_leaves_the_quit_alone() {
    let rig = Rig::new();
    rig.hold("1.2.0").await;
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();
    assert!(coordinator.begin());

    let install = install_update_impl(&rig.updates, &coordinator, &intake, answers([])).await;

    assert!(matches!(install, Err(InstallError::NotReady { .. })));
    assert_eq!(coordinator.phase(), QuitPhase::Checking);
    assert_eq!(intake.closed(), None);
    assert_eq!(rig.state(), ready("1.2.0"));
}

#[tokio::test]
async fn active_work_at_the_first_check_refuses_without_closing_intake() {
    let rig = Rig::new();
    let held = rig.hold("1.2.0").await;
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();
    let seen = RefCell::new(Vec::new());

    let install = install_update_impl(&rig.updates, &coordinator, &intake, || {
        seen.borrow_mut().push(intake.closed());
        std::future::ready(true)
    })
    .await;

    assert_eq!(install, Err(InstallError::active_work()));
    assert_eq!(*seen.borrow(), [None], "one check, with intake open");
    assert_eq!(intake.closed(), None);
    assert_eq!(rig.state(), ready("1.2.0"));
    assert!(held.installs().is_empty());
    assert!(coordinator.begin());
}

#[tokio::test]
async fn active_work_at_the_second_check_refuses_and_reopens_intake() {
    let rig = Rig::new();
    let held = rig.hold("1.2.0").await;
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();
    let seen = RefCell::new(Vec::new());
    let mut script = answers([false, true]);

    let install = install_update_impl(&rig.updates, &coordinator, &intake, || {
        seen.borrow_mut().push(intake.closed());
        script()
    })
    .await;

    assert_eq!(install, Err(InstallError::active_work()));
    assert_eq!(*seen.borrow(), [None, Some(IntakeClosed::Updating)]);
    assert_eq!(intake.closed(), None);
    assert_eq!(rig.state(), ready("1.2.0"));
    assert!(held.installs().is_empty());
    assert!(coordinator.begin());
}

#[tokio::test]
async fn an_exit_after_intake_closes_reopens_it_and_releases_the_coordinator() {
    // The command's future is dropped while the second check waits.
    let rig = Rig::new();
    rig.hold("1.2.0").await;
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();
    let mut checks = 0;
    let install = install_update_impl(&rig.updates, &coordinator, &intake, || {
        checks += 1;
        let first = checks == 1;
        async move {
            if !first {
                std::future::pending::<()>().await;
            }
            false
        }
    });
    let mut install = Box::pin(install);
    assert!(futures::poll!(&mut install).is_pending());
    assert_eq!(intake.closed(), Some(IntakeClosed::Updating));

    drop(install);

    assert_eq!(intake.closed(), None);
    assert_eq!(rig.state(), ready("1.2.0"));
    assert!(coordinator.begin());
}

#[tokio::test]
async fn an_install_that_does_not_finish_returns_to_ready_with_an_error() {
    let rig = Rig::new();
    let held = rig.hold("1.2.0").await;
    held.set_install(Install::Panics);
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();

    let install =
        install_update_impl(&rig.updates, &coordinator, &intake, answers([false, false])).await;

    assert_eq!(
        install,
        Err(InstallError::InstallFailed {
            message: DID_NOT_FINISH.to_owned()
        })
    );
    assert_eq!(
        rig.state(),
        UpdateState::Ready {
            version: "1.2.0".to_owned(),
            install_error: Some(DID_NOT_FINISH.to_owned()),
        }
    );
    assert_eq!(intake.closed(), None);
    assert!(coordinator.begin());
}

#[tokio::test]
async fn an_install_that_does_not_finish_resets_its_state_before_it_releases_intake_and_quit() {
    // Once the coordinator is released a second install can start, and a
    // reset after that would overwrite the second install's state.
    let coordinator = Arc::new(QuitCoordinator::new());
    let intake = WorkIntake::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let rig = {
        let (coordinator, intake, seen) =
            (Arc::clone(&coordinator), intake.clone(), Arc::clone(&seen));
        Rig::observed(move |event| {
            if matches!(
                event.state,
                UpdateState::Ready {
                    install_error: Some(_),
                    ..
                }
            ) {
                lock(&seen).push((coordinator.phase(), intake.closed()));
            }
        })
    };
    let held = rig.hold("1.2.0").await;
    held.set_install(Install::Panics);

    let install =
        install_update_impl(&rig.updates, &coordinator, &intake, answers([false, false])).await;

    assert!(
        matches!(install, Err(InstallError::InstallFailed { .. })),
        "{install:?}"
    );
    assert_eq!(
        *lock(&seen),
        [(QuitPhase::Checking, Some(IntakeClosed::Updating))],
        "the state was reset while intake was closed and Quit was held"
    );
}

#[tokio::test]
async fn a_failed_install_returns_to_ready_with_the_error_and_can_be_tried_again() {
    let rig = Rig::new();
    let held = rig.hold("1.2.0").await;
    held.set_install(Install::Fails(InstallFailure::Failed(
        "Failed to move the new app into place".to_owned(),
    )));
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();

    let install =
        install_update_impl(&rig.updates, &coordinator, &intake, answers([false, false])).await;

    assert_eq!(
        install,
        Err(InstallError::InstallFailed {
            message: "Failed to move the new app into place".to_owned()
        })
    );
    assert_eq!(
        rig.state(),
        UpdateState::Ready {
            version: "1.2.0".to_owned(),
            install_error: Some("Failed to move the new app into place".to_owned()),
        }
    );
    assert_eq!(intake.closed(), None);
    assert_eq!(coordinator.phase(), QuitPhase::Running, "no shutdown ran");

    held.set_install(Install::Succeeds);
    let again =
        install_update_impl(&rig.updates, &coordinator, &intake, answers([false, false])).await;
    assert_eq!(again, Ok(()));
    assert_eq!(held.installs().len(), 2);
}

#[tokio::test]
async fn an_install_that_cannot_restore_the_old_app_needs_a_reinstall() {
    let rig = Rig::new();
    let held = rig.hold("1.2.0").await;
    let message = "failed to install the update and to restore the previous app";
    held.set_install(Install::Fails(InstallFailure::PreviousAppNotRestored(
        message.to_owned(),
    )));
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();

    let install =
        install_update_impl(&rig.updates, &coordinator, &intake, answers([false, false])).await;

    assert!(matches!(install, Err(InstallError::InstallFailed { .. })));
    assert_eq!(
        rig.state(),
        UpdateState::ReinstallNeeded {
            message: message.to_owned()
        }
    );
    assert_eq!(intake.closed(), None);
    assert!(coordinator.begin());
    returns_at_once(rig.updates.check()).await;
    assert_eq!(rig.checks_started(), 1, "no check runs in reinstall_needed");
}

#[tokio::test]
async fn a_successful_install_leaves_the_app_shutting_down_with_intake_closed() {
    let rig = Rig::new();
    let held = rig.hold("1.2.0").await;
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();

    let install =
        install_update_impl(&rig.updates, &coordinator, &intake, answers([false, false])).await;

    assert_eq!(install, Ok(()));
    assert_eq!(held.installs(), [b"archive".to_vec()]);
    assert_eq!(coordinator.phase(), QuitPhase::ShuttingDown);
    assert_eq!(intake.closed(), Some(IntakeClosed::Updating));
    assert_eq!(
        rig.state(),
        UpdateState::Installing {
            version: "1.2.0".to_owned()
        }
    );
}

#[tokio::test]
async fn a_second_install_while_installing_does_nothing() {
    let rig = Rig::new();
    let held = rig.hold("1.2.0").await;
    let (finish, waiting) = std::sync::mpsc::channel();
    held.set_install(Install::WaitsFor(waiting));
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();

    let first = install_update_impl(&rig.updates, &coordinator, &intake, answers([false, false]));
    let second = async {
        until("the install starts", || {
            matches!(rig.state(), UpdateState::Installing { .. })
        })
        .await;
        let again = install_update_impl(&rig.updates, &coordinator, &intake, answers([])).await;
        assert!(matches!(again, Err(InstallError::NotReady { .. })));
        assert_eq!(intake.closed(), Some(IntakeClosed::Updating));
        assert_eq!(coordinator.phase(), QuitPhase::Checking);
        returns_at_once(rig.updates.check()).await;
        assert_eq!(rig.checks_started(), 1, "no check starts while installing");
        assert!(matches!(rig.state(), UpdateState::Installing { .. }));
        finish.send(()).unwrap();
    };
    let (first, ()) = tokio::join!(first, second);

    assert_eq!(first, Ok(()));
    assert_eq!(held.installs().len(), 1);
}

/// Hold 1.2.0 with a download of 1.3.0 running, which the test finishes by
/// sending on the returned channel.
async fn hold_with_a_download_running(
    rig: &Rig,
) -> (
    Arc<FakeRelease>,
    tokio::sync::mpsc::UnboundedSender<Result<Vec<u8>, String>>,
    tokio::task::JoinHandle<()>,
) {
    let held = rig.hold("1.2.0").await;
    let (newer, downloads) = FakeRelease::new("1.3.0");
    rig.offer(&newer);
    let check = spawn_check(rig);
    until("the newer release downloads", || {
        newer.downloads_started() == 1
    })
    .await;
    (held, downloads, check)
}

#[tokio::test]
async fn a_download_that_finishes_during_the_install_is_ignored() {
    let rig = Rig::new();
    let (held, downloads, check) = hold_with_a_download_running(&rig).await;
    let (finish, waiting) = std::sync::mpsc::channel();
    held.set_install(Install::WaitsFor(waiting));
    let coordinator = QuitCoordinator::new();
    let intake = WorkIntake::new();

    let install = install_update_impl(&rig.updates, &coordinator, &intake, answers([false, false]));
    let during = async {
        until("the install starts", || {
            matches!(rig.state(), UpdateState::Installing { .. })
        })
        .await;
        downloads.send(Ok(b"newer".to_vec())).unwrap();
        check.await.unwrap();
        assert_eq!(
            rig.state(),
            UpdateState::Installing {
                version: "1.2.0".to_owned()
            }
        );
        finish.send(()).unwrap();
    };
    let (install, ()) = tokio::join!(install, during);

    assert_eq!(install, Ok(()));
}

#[tokio::test]
async fn a_download_that_finishes_after_reinstall_is_needed_is_ignored() {
    let rig = Rig::new();
    let (held, downloads, check) = hold_with_a_download_running(&rig).await;
    held.set_install(Install::Fails(InstallFailure::PreviousAppNotRestored(
        "not restored".to_owned(),
    )));

    let install = install_update_impl(
        &rig.updates,
        &QuitCoordinator::new(),
        &WorkIntake::new(),
        answers([false, false]),
    )
    .await;
    assert!(install.is_err());
    downloads.send(Ok(b"newer".to_vec())).unwrap();
    check.await.unwrap();

    assert_eq!(
        rig.state(),
        UpdateState::ReinstallNeeded {
            message: "not restored".to_owned()
        }
    );
}

#[tokio::test]
async fn a_download_that_finishes_after_a_failed_install_is_ignored_and_checks_continue() {
    let rig = Rig::new();
    let (held, downloads, check) = hold_with_a_download_running(&rig).await;
    held.set_install(Install::Fails(InstallFailure::Failed(
        "cancelled".to_owned(),
    )));
    let failed = UpdateState::Ready {
        version: "1.2.0".to_owned(),
        install_error: Some("cancelled".to_owned()),
    };

    let install = install_update_impl(
        &rig.updates,
        &QuitCoordinator::new(),
        &WorkIntake::new(),
        answers([false, false]),
    )
    .await;
    assert!(install.is_err());
    assert_eq!(rig.state(), failed);

    // The install discarded the running download, so a trigger checks again.
    let (same, _same_downloads) = FakeRelease::new("1.2.0");
    rig.offer(&same);
    returns_at_once(rig.updates.check()).await;
    assert_eq!(rig.checks_started(), 3);

    downloads.send(Ok(b"newer".to_vec())).unwrap();
    check.await.unwrap();
    assert_eq!(rig.state(), failed);
}

#[tokio::test]
async fn the_development_fake_offers_the_next_patch_version_and_installs_as_asked() {
    let running = semver::Version::new(0, 0, 1);
    for (value, succeeds, restores) in [
        ("ready", true, true),
        ("failed", false, true),
        ("reinstall", false, false),
    ] {
        let source = dev_fake(value, &running).expect("a known value");
        let release = source.check().await.unwrap().expect("an offered release");
        assert_eq!(release.version(), "0.0.2");
        let archive = release.download().await.unwrap();
        let installed = release.install(&archive);
        assert_eq!(installed.is_ok(), succeeds, "{value}");
        assert_eq!(
            !matches!(installed, Err(InstallFailure::PreviousAppNotRestored(_))),
            restores,
            "{value}"
        );
    }
    assert!(dev_fake("yes", &running).is_none());
}

#[test]
fn only_the_release_config_registers_the_plugin() {
    let base = read_config("tauri.conf.json");
    let source_build: tauri::Config = serde_json::from_value(base.clone()).unwrap();
    assert!(!updater_configured(&source_build));

    let release = merge_patch(base, read_config("tauri.release.conf.json"));
    let release_build: tauri::Config = serde_json::from_value(release).unwrap();
    assert!(updater_configured(&release_build));
}

/// `tauri::Config` keeps plugin entries as untyped JSON, so this parses the
/// entry as the plugin does at startup. The plugin refuses an endpoint that is
/// not https only in a release build, so the scheme is checked here.
#[test]
fn the_release_config_parses_as_an_updater_config() {
    let release = merge_patch(
        read_config("tauri.conf.json"),
        read_config("tauri.release.conf.json"),
    );
    let release_build: tauri::Config = serde_json::from_value(release).unwrap();
    let entry = release_build.plugins.0["updater"].clone();

    let updater: tauri_plugin_updater::Config = serde_json::from_value(entry).unwrap();

    assert!(!updater.endpoints.is_empty());
    for endpoint in &updater.endpoints {
        assert_eq!(endpoint.scheme(), "https", "{endpoint}");
    }
}

fn read_config(name: &str) -> serde_json::Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// JSON merge patch (RFC 7396), which is how the Tauri CLI applies `--config`.
fn merge_patch(base: serde_json::Value, patch: serde_json::Value) -> serde_json::Value {
    let serde_json::Value::Object(patch) = patch else {
        return patch;
    };
    let mut base = match base {
        serde_json::Value::Object(base) => base,
        _ => serde_json::Map::new(),
    };
    for (key, value) in patch {
        if value.is_null() {
            base.remove(&key);
        } else {
            let merged = merge_patch(base.remove(&key).unwrap_or_default(), value);
            base.insert(key, merged);
        }
    }
    serde_json::Value::Object(base)
}
