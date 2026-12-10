use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

/// The refusal text of a turn sent while Switchboard shuts down, and of a
/// workflow run or forward started then.
pub const SHUTTING_DOWN: &str = "Switchboard is shutting down.";

/// Why the app refuses new work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntakeClosed {
    /// An update is being installed. The install can still fail, after which
    /// the app accepts work again, so a refusal asks for the work again.
    Updating,
    ShuttingDown,
}

impl IntakeClosed {
    /// The text a refused turn fails with.
    #[must_use]
    pub fn turn_refusal(self) -> &'static str {
        match self {
            Self::Updating => "Not sent: Switchboard was installing an update. Send it again.",
            Self::ShuttingDown => SHUTTING_DOWN,
        }
    }

    /// The text a refused workflow run or forward fails with.
    #[must_use]
    pub fn start_refusal(self) -> &'static str {
        match self {
            Self::Updating => "Not started: Switchboard was installing an update. Start it again.",
            Self::ShuttingDown => SHUTTING_DOWN,
        }
    }
}

// Ordered by strength: `WorkIntake::close` keeps the larger value.
const OPEN: u8 = 0;
const UPDATING: u8 = 1;
const SHUTTING_DOWN_STATE: u8 = 2;

/// Whether the app accepts new turns, workflow runs, and forwards. One value
/// for the app, shared by `AppState` and every dispatch factory.
///
/// A workflow run or forward reads it while holding the lock of the map it
/// registers in, and an update closes it before it reads those maps under
/// the same locks, so each registration either counts as active work or is
/// refused.
#[derive(Debug, Clone, Default)]
pub struct WorkIntake(Arc<AtomicU8>);

impl WorkIntake {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `None` while the app accepts work, else why it refuses.
    #[must_use]
    pub fn closed(&self) -> Option<IntakeClosed> {
        match self.0.load(Ordering::SeqCst) {
            OPEN => None,
            UPDATING => Some(IntakeClosed::Updating),
            _ => Some(IntakeClosed::ShuttingDown),
        }
    }

    pub fn close(&self, reason: IntakeClosed) {
        let value = match reason {
            IntakeClosed::Updating => UPDATING,
            IntakeClosed::ShuttingDown => SHUTTING_DOWN_STATE,
        };
        // The larger value wins, so an update's close never replaces a
        // shutdown's, which `reopen_after_update` would then reopen.
        self.0.fetch_max(value, Ordering::SeqCst);
    }

    /// Accept work again after an update that did not install. Only
    /// [`IntakeClosed::Updating`] reopens: a shutdown never does.
    pub fn reopen_after_update(&self) {
        let _ = self
            .0
            .compare_exchange(UPDATING, OPEN, Ordering::SeqCst, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitPhase {
    Running,
    Checking,
    Confirming,
    ShuttingDown,
    Approved,
}

/// Coordinates application Quit without changing work until the user decides.
/// Window close is a separate hide/show policy.
pub struct QuitCoordinator {
    phase: Mutex<QuitPhase>,
}

impl QuitCoordinator {
    #[must_use]
    pub fn new() -> Self {
        Self {
            phase: Mutex::new(QuitPhase::Running),
        }
    }

    pub fn begin(&self) -> bool {
        let mut phase = lock(&self.phase);
        if *phase != QuitPhase::Running {
            return false;
        }
        *phase = QuitPhase::Checking;
        true
    }

    pub fn begin_confirmation(&self) -> bool {
        let mut phase = lock(&self.phase);
        if *phase != QuitPhase::Checking {
            return false;
        }
        *phase = QuitPhase::Confirming;
        true
    }

    pub fn begin_shutdown(&self) -> bool {
        let mut phase = lock(&self.phase);
        if !matches!(*phase, QuitPhase::Checking | QuitPhase::Confirming) {
            return false;
        }
        *phase = QuitPhase::ShuttingDown;
        true
    }

    pub fn cancel(&self) {
        let mut phase = lock(&self.phase);
        if matches!(*phase, QuitPhase::Checking | QuitPhase::Confirming) {
            *phase = QuitPhase::Running;
        }
    }

    pub fn approve_exit(&self) {
        let mut phase = lock(&self.phase);
        if *phase == QuitPhase::ShuttingDown {
            *phase = QuitPhase::Approved;
        }
    }

    #[must_use]
    pub fn exit_is_approved(&self) -> bool {
        *lock(&self.phase) == QuitPhase::Approved
    }

    #[cfg(test)]
    pub(crate) fn phase(&self) -> QuitPhase {
        *lock(&self.phase)
    }
}

impl Default for QuitCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_quit_restores_running_state() {
        let coordinator = QuitCoordinator::new();

        assert!(coordinator.begin());
        assert!(coordinator.begin_confirmation());
        coordinator.cancel();

        assert_eq!(coordinator.phase(), QuitPhase::Running);
        assert!(coordinator.begin());
    }

    #[test]
    fn intake_reopens_after_an_update_but_never_after_a_shutdown() {
        let intake = WorkIntake::new();
        assert_eq!(intake.closed(), None);

        intake.close(IntakeClosed::Updating);
        assert_eq!(intake.closed(), Some(IntakeClosed::Updating));
        intake.reopen_after_update();
        assert_eq!(intake.closed(), None);

        intake.close(IntakeClosed::ShuttingDown);
        intake.reopen_after_update();
        assert_eq!(intake.closed(), Some(IntakeClosed::ShuttingDown));

        intake.close(IntakeClosed::Updating);
        assert_eq!(intake.closed(), Some(IntakeClosed::ShuttingDown));
        intake.reopen_after_update();
        assert_eq!(intake.closed(), Some(IntakeClosed::ShuttingDown));
    }

    #[test]
    fn repeated_quit_requests_are_single_flight_and_approved_exit_passes() {
        let coordinator = QuitCoordinator::new();

        assert!(coordinator.begin());
        assert!(!coordinator.begin());
        assert!(coordinator.begin_shutdown());
        coordinator.approve_exit();

        assert!(coordinator.exit_is_approved());
        assert!(!coordinator.begin());
    }
}
