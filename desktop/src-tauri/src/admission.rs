use std::collections::HashMap;
use std::sync::Mutex;

use switchboard_core::{CoreError, ProjectEntry, ProjectId};
use tokio_util::sync::CancellationToken;

use crate::error::AppError;
use crate::ops::read::project_is_busy;
use crate::state::{AppState, lock, persist_workspace};

#[derive(Default)]
pub(crate) struct ProjectAdmission {
    archive_revision: u64,
    admission_revision: u64,
    reservations: usize,
}

pub(crate) type Admissions = Mutex<HashMap<ProjectId, ProjectAdmission>>;

pub(crate) struct Reservation<'a> {
    admissions: &'a Admissions,
    project_id: ProjectId,
}

impl Reservation<'_> {
    pub(crate) fn project_id(&self) -> ProjectId {
        self.project_id
    }

    pub(crate) fn check_recipient(
        &self,
        project_id: ProjectId,
        agent_id: switchboard_core::AgentId,
    ) -> Result<(), AppError> {
        if project_id == self.project_id {
            Ok(())
        } else {
            Err(AppError::UnknownRecipient {
                project_id: self.project_id,
                agent_id,
            })
        }
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if let Some(project) = lock(self.admissions).get_mut(&self.project_id) {
            project.reservations -= 1;
        }
    }
}

pub(crate) fn indexed_project(state: &AppState, id: ProjectId) -> Result<ProjectEntry, AppError> {
    state
        .store
        .list_projects()?
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| CoreError::ProjectNotFound(id).into())
}

pub(crate) fn archive_revision(
    admissions: &HashMap<ProjectId, ProjectAdmission>,
    project_id: ProjectId,
) -> u64 {
    admissions
        .get(&project_id)
        .map_or(0, |p| p.archive_revision)
}

fn require_active(
    state: &AppState,
    entry: &ProjectEntry,
    revision: Option<u64>,
    admissions: &HashMap<ProjectId, ProjectAdmission>,
) -> Result<(), AppError> {
    if lock(&state.workspace).is_archived(entry.id) {
        return Err(AppError::ProjectArchived {
            project_id: entry.id,
            name: entry.name.clone(),
        });
    }
    if revision.is_some_and(|expected| expected != archive_revision(admissions, entry.id)) {
        return Err(AppError::ArchiveChangedDuringPreparation {
            name: entry.name.clone(),
        });
    }
    Ok(())
}

pub(crate) fn check(
    state: &AppState,
    project_id: ProjectId,
    revision: Option<u64>,
) -> Result<(), AppError> {
    let _registry = lock(&state.registry_write);
    let entry = indexed_project(state, project_id)?;
    require_active(state, &entry, revision, &lock(&state.admissions))
}

pub(crate) fn reserve(
    state: &AppState,
    project_id: ProjectId,
    revision: Option<u64>,
) -> Result<Reservation<'_>, AppError> {
    let _registry = lock(&state.registry_write);
    let entry = indexed_project(state, project_id)?;
    let mut admissions = lock(&state.admissions);
    require_active(state, &entry, revision, &admissions)?;
    let project = admissions.entry(project_id).or_default();
    project.admission_revision += 1;
    project.reservations += 1;
    Ok(Reservation {
        admissions: &state.admissions,
        project_id,
    })
}

pub(crate) fn has_reservations(state: &AppState, project_id: ProjectId) -> bool {
    lock(&state.admissions)
        .get(&project_id)
        .is_some_and(|project| project.reservations > 0)
}

pub(crate) async fn archive(
    state: &AppState,
    project_id: ProjectId,
    cancel: &CancellationToken,
) -> Result<bool, AppError> {
    let entry = indexed_project(state, project_id)?;
    let busy = || AppError::ArchiveProjectBusy {
        name: entry.name.clone(),
    };
    loop {
        let revision = {
            let admissions = lock(&state.admissions);
            if admissions
                .get(&project_id)
                .is_some_and(|p| p.reservations > 0)
            {
                return Err(busy());
            }
            admissions
                .get(&project_id)
                .map_or(0, |p| p.admission_revision)
        };
        if project_is_busy(state, project_id, cancel).await? {
            return Err(busy());
        }
        crate::commands::wait_at_archive_idle_seam(state).await;
        if cancel.is_cancelled() {
            return Err(AppError::Interrupted);
        }
        let changed = {
            let _registry = lock(&state.registry_write);
            indexed_project(state, project_id)?;
            if lock(&state.maintenance).contains(&project_id) {
                return Err(AppError::ProjectUnderMaintenance(project_id));
            }
            let mut admissions = lock(&state.admissions);
            let project = admissions.entry(project_id).or_default();
            if project.reservations > 0 {
                return Err(busy());
            }
            // An admitted request can reach the actor or live-run registry
            // and release its reservation before the idle observation returns.
            if project.admission_revision != revision {
                continue;
            }
            transition(state, project_id, project, true)
        };
        publish(state, changed);
        return Ok(changed);
    }
}

pub(crate) fn unarchive(state: &AppState, project_id: ProjectId) -> Result<bool, AppError> {
    let changed = {
        let _registry = lock(&state.registry_write);
        indexed_project(state, project_id)?;
        let mut admissions = lock(&state.admissions);
        transition(
            state,
            project_id,
            admissions.entry(project_id).or_default(),
            false,
        )
    };
    publish(state, changed);
    Ok(changed)
}

fn transition(
    state: &AppState,
    project_id: ProjectId,
    admission: &mut ProjectAdmission,
    archived: bool,
) -> bool {
    let changed = lock(&state.workspace).set_archived(project_id, archived);
    if changed {
        admission.archive_revision += 1;
    }
    changed
}

fn publish(state: &AppState, changed: bool) {
    if changed {
        persist_workspace(state);
        state.desktop_sync.projects_changed();
    }
}
