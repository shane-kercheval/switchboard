//! The change tier: create, rename, archive, model and effort, removing an
//! agent, and dismissing a failed workflow run. Each opens the project in Rust
//! first (a no-op when loaded) where the change needs it, then notifies the
//! window without waiting on it.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use switchboard_core::{
    AUTO_COMPACTION_LIMIT, AgentId, AgentRecord, AgentSelection, CoreError, HarnessKind, ProjectId,
    ProjectSummary, normalize_selection,
};
use switchboard_harness::antigravity::{EFFORT_LEVELS, model_catalog};
use switchboard_harness::model_list;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::commands::{
    ProjectListing, check_compaction_limit_name, create_agent_in_project_impl, create_project_impl,
    list_projects_impl, open_project_impl, remove_agent_impl, rename_agent_impl,
    rename_project_impl, update_agent_selection_impl,
};
use crate::error::AppError;
use crate::state::{AppState, lock};
use crate::workflow_commands::{abandon_workflow_run_impl, classify_run_file, read_run_files};

use super::context::{CONTEXT_READ_WAIT, ContextState};
use super::handle::AppStateHandle;
use super::read::{agent_in_project, as_reported, start_context_read};

/// Create a project for `directory`. Seeds no agents: the desktop seeds one
/// per installed harness, but an orchestrator adds the agents it wants.
pub fn create_project(
    state: &AppState,
    name: &str,
    directory: &str,
) -> Result<ProjectSummary, AppError> {
    let summary = create_project_impl(state, name, directory)?;
    state.desktop_sync.projects_changed();
    Ok(summary)
}

/// Rename a project. Store-only, like the desktop's rename: it needs neither
/// the working directory nor the agent cache, so it deliberately does not
/// open the project — opening would refuse a rename while another process
/// holds the project, for nothing in return.
pub fn rename_project(
    state: &AppState,
    project_id: ProjectId,
    name: &str,
) -> Result<ProjectListing, AppError> {
    let listing = rename_project_impl(state, project_id, name)?;
    state.desktop_sync.projects_changed();
    Ok(listing)
}

/// A project after an archive or unarchive: its listing without the busy status
/// `list_projects` adds.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ArchiveChange {
    #[serde(flatten)]
    pub listing: ProjectListing,
    /// False when the project was already in the state asked for.
    pub changed: bool,
}

pub async fn archive_project(
    state: &AppState,
    project_id: ProjectId,
    cancel: &CancellationToken,
) -> Result<ArchiveChange, AppError> {
    let mut listing = listed_project(state, project_id)?;
    let changed = crate::admission::archive(state, project_id, cancel).await?;
    listing.archived = true;
    Ok(ArchiveChange { listing, changed })
}

pub fn unarchive_project(
    state: &AppState,
    project_id: ProjectId,
) -> Result<ArchiveChange, AppError> {
    let mut listing = listed_project(state, project_id)?;
    let changed = crate::admission::unarchive(state, project_id)?;
    listing.archived = false;
    Ok(ArchiveChange { listing, changed })
}

/// The project's listing, or `ProjectNotFound` if the index has no such ID.
fn listed_project(state: &AppState, project_id: ProjectId) -> Result<ProjectListing, AppError> {
    list_projects_impl(state)?
        .into_iter()
        .find(|listing| listing.id == project_id)
        .ok_or_else(|| CoreError::ProjectNotFound(project_id).into())
}

/// Create an agent. An argument left out takes its value from Agent Defaults,
/// and a blank one leaves the choice to the harness. A default compaction limit
/// the model cannot take is saved as it is; one the caller names has to fit.
pub fn create_agent(
    state: &AppState,
    project_id: ProjectId,
    name: &str,
    harness: HarnessKind,
    model: Option<String>,
    effort: Option<String>,
    compaction_limit: Option<String>,
) -> Result<AgentRecord, AppError> {
    crate::admission::check(state, project_id, None)?;
    open_project_impl(state, project_id)?;
    let defaults = lock(&state.preferences)
        .agent_defaults
        .get(&harness)
        .cloned()
        .unwrap_or_default();
    let explicit_effort = effort.is_some();
    let selection = AgentSelection {
        model: model.or(defaults.default_model),
        effort: effort.or(defaults.default_effort),
        model_choices: defaults.model_choices,
        effort_choices: defaults.effort_choices,
        compaction_limit: defaults.default_compaction_limit,
    };
    let mut selection = resolve_mcp_effort(harness, selection, explicit_effort)?;
    if let Some(value) = compaction_limit {
        let named = normalize_selection(Some(value));
        if let Some(name) = &named {
            check_limit_for_model(harness, selection.model.as_deref(), name)?;
        }
        selection.compaction_limit = named.or_else(|| cleared_limit(harness));
    }
    let record = create_agent_in_project_impl(state, project_id, name, harness, selection)?;
    state.desktop_sync.roster_changed(project_id);
    Ok(as_reported(record))
}

pub fn rename_agent(
    state: &AppState,
    project_id: ProjectId,
    agent_id: AgentId,
    name: &str,
) -> Result<AgentRecord, AppError> {
    open_project_impl(state, project_id)?;
    agent_in_project(state, project_id, agent_id)?;
    let record = rename_agent_impl(state, agent_id, name)?;
    state.desktop_sync.roster_changed(project_id);
    Ok(as_reported(record))
}

/// What a removal took away, so the caller's report can name it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RemovedAgent {
    pub agent_id: AgentId,
    pub name: String,
}

/// Remove an agent from its project: Switchboard's record of it and its
/// sidecar go, and the window drops its card and conversation. The harness's
/// own session file stays on disk. Unlike the window's remove, which cancels
/// whatever the agent is doing, this refuses an agent with work running or
/// queued, and refuses while a workflow runs in the project, since a later
/// step may send to the agent: a caller that cannot see the agent's pane
/// stops that work on purpose, not as a side effect.
///
/// Runs as its own task, as a send does, so cancelling the tool call cannot
/// leave a removal half-done; the caller only stops waiting for its answer.
///
/// While it runs, no workflow can start in the project (see
/// [`AppState::agent_removals`]). The busy check is an observation: a message
/// that reaches the agent between it and the shutdown is cancelled by the
/// removal, and its sender sees it cancelled. Nothing can start the agent
/// again once it is removed.
pub async fn remove_agent(
    handle: Arc<dyn AppStateHandle>,
    project_id: ProjectId,
    agent_id: AgentId,
) -> Result<RemovedAgent, AppError> {
    tokio::spawn(run_removal(handle, project_id, agent_id))
        .await
        .unwrap_or_else(|join_error| {
            Err(AppError::Internal(format!(
                "the removal task did not finish: {join_error}"
            )))
        })
}

async fn run_removal(
    handle: Arc<dyn AppStateHandle>,
    project_id: ProjectId,
    agent_id: AgentId,
) -> Result<RemovedAgent, AppError> {
    let state = handle.app_state();
    open_project_impl(state, project_id)?;
    let agent = agent_in_project(state, project_id, agent_id)?;
    let _reserved = RemovalReservation::take(state, project_id, &agent.name)?;
    if !state.dispatcher.accepts_now(agent_id).await {
        return Err(AppError::RemoveAgentBusy { name: agent.name });
    }
    let removed = remove_agent_impl(state, agent_id).await;
    // Whatever the outcome: a removal can fail after the record is gone, and
    // the window should show what the registry holds either way.
    state.desktop_sync.roster_changed(project_id);
    removed?;
    tracing::info!(%project_id, %agent_id, name = %agent.name, "agent removed");
    Ok(RemovedAgent {
        agent_id,
        name: agent.name,
    })
}

/// A project held against workflow starts while one of its agents is removed,
/// released when dropped, however the removal ends.
struct RemovalReservation<'a> {
    state: &'a AppState,
    project_id: ProjectId,
}

impl<'a> RemovalReservation<'a> {
    /// Refuses when a workflow already runs in the project. The check and the
    /// reservation happen under the lock a workflow takes to register, so a
    /// run either registered first (and this refuses) or will find the
    /// reservation.
    fn take(state: &'a AppState, project_id: ProjectId, name: &str) -> Result<Self, AppError> {
        let runs = lock(&state.workflow_runs);
        if runs.values().any(|run| run.project_id == project_id) {
            return Err(AppError::RemoveAgentWorkflowRunning {
                name: name.to_owned(),
            });
        }
        *lock(&state.agent_removals)
            .in_progress
            .entry(project_id)
            .or_insert(0) += 1;
        drop(runs);
        Ok(Self { state, project_id })
    }
}

impl Drop for RemovalReservation<'_> {
    fn drop(&mut self) {
        let mut removals = lock(&self.state.agent_removals);
        if let Some(count) = removals.in_progress.get_mut(&self.project_id) {
            *count -= 1;
            if *count == 0 {
                removals.in_progress.remove(&self.project_id);
            }
        }
    }
}

/// One axis of an agent's selection as a caller states it. Absent means
/// unchanged; an explicit `null` means reset to the harness's default. The
/// distinction matters because a record with no model means "use the harness
/// default", so a caller changing only the effort must not wipe the model.
///
/// Deserialized by hand: serde reads a JSON `null` on `Option<Option<T>>` as
/// the outer `None`, which would make `null` mean "unchanged". Here any value
/// that is present, `null` included, is `Some(..)`; the field it sits in must
/// carry `#[serde(default)]` so an omitted field is `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SelectionChange(pub Option<Option<String>>);

impl<'de> Deserialize<'de> for SelectionChange {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let present: Option<String> = Option::deserialize(deserializer)?;
        Ok(Self(Some(present)))
    }
}

impl SelectionChange {
    #[must_use]
    pub fn unchanged() -> Self {
        Self(None)
    }

    #[must_use]
    pub fn set(value: impl Into<String>) -> Self {
        Self(Some(Some(value.into())))
    }

    #[must_use]
    pub fn reset() -> Self {
        Self(Some(None))
    }

    fn apply(&self, current: Option<String>) -> Option<String> {
        match &self.0 {
            None => current,
            Some(value) => value.clone(),
        }
    }
}

/// The parts of an agent's selection a caller changed; every absent part is
/// left as it is. Callers send only what the user (or orchestrator) changed,
/// so two clients changing different settings at once both keep their
/// change: a whole-selection write would put back the stale copy of the
/// setting the writer did not touch. Changes to the same setting resolve as
/// last write wins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SelectionChanges {
    #[serde(default)]
    pub model: SelectionChange,
    #[serde(default)]
    pub effort: SelectionChange,
    #[serde(default)]
    pub model_choices: Option<Vec<String>>,
    #[serde(default)]
    pub effort_choices: Option<Vec<String>>,
    /// `null` or a blank string sets `auto`, not the limit a new agent starts
    /// with. On a harness without a limit both change nothing.
    #[serde(default)]
    pub compaction_limit: SelectionChange,
}

impl SelectionChanges {
    /// The whole selection to write, given the record as it is now. Called
    /// under the registry lock, so `current` is the latest write. Refuses a
    /// compaction limit this change names that is not one of the harness's
    /// options; the saved one is kept unchecked, so a record holding a name this
    /// version does not list still takes a change of its model.
    pub fn apply(&self, current: &AgentRecord) -> Result<AgentSelection, AppError> {
        let compaction_limit = match &self.compaction_limit.0 {
            None => current.compaction_limit.clone(),
            Some(value) => {
                let name = normalize_selection(value.clone());
                if let Some(name) = &name {
                    check_compaction_limit_name(current.harness, name)?;
                }
                name.or_else(|| cleared_limit(current.harness))
            }
        };
        Ok(AgentSelection {
            model: self.model.apply(current.model.clone()),
            effort: self.effort.apply(current.effort.clone()),
            model_choices: self
                .model_choices
                .clone()
                .unwrap_or_else(|| current.model_choices.clone()),
            effort_choices: self
                .effort_choices
                .clone()
                .unwrap_or_else(|| current.effort_choices.clone()),
            compaction_limit,
        })
    }
}

/// What clearing a compaction limit saves: `auto`, or nothing for a harness
/// without a limit.
fn cleared_limit(harness: HarnessKind) -> Option<String> {
    harness
        .default_compaction_limit()
        .map(|_| AUTO_COMPACTION_LIMIT.to_owned())
}

/// An agent's record after a change.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ChangedAgent {
    #[serde(flatten)]
    pub record: AgentRecord,
    /// The change moved the agent to a model whose compaction limit its
    /// conversation has already reached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Change an agent's model, effort and compaction limit, leaving quick choices
/// to the window. Validates explicit effort or repairs kept effort for known
/// models under the same registry lock as the merge and write.
///
/// A new compaction limit has to be larger than the conversation, or the
/// harness would compact at once. That comparison runs under the lock too, on
/// the size Switchboard holds then. When nothing has reported for the agent
/// since launch, the session file is read first, for up to
/// [`CONTEXT_READ_WAIT`]. A change of model alone never waits: it is saved, with
/// a warning when the conversation has reached the limit it leads to.
pub async fn set_agent_model_and_effort(
    state: &AppState,
    project_id: ProjectId,
    agent_id: AgentId,
    changes: &SelectionChanges,
    home_dir: &Path,
    cancel: &CancellationToken,
) -> Result<ChangedAgent, AppError> {
    open_project_impl(state, project_id)?;
    let record = agent_in_project(state, project_id, agent_id)?;
    if *changes == SelectionChanges::default() {
        return Ok(ChangedAgent {
            record: as_reported(record),
            warning: None,
        });
    }
    // Merged here as well as under the lock, so a change that would be refused
    // anyway is refused without waiting on a file.
    let planned = merged_selection(&record, changes)?;
    if moves_limit(&record, changes, &planned)
        && state.context.lookup(agent_id) == ContextState::Unknown
    {
        let mut read = start_context_read(state, project_id, &record, home_dir)?;
        let finished = async move {
            // The guard the wait returns is dropped here, so nothing
            // non-`Send` is held across the select.
            let _ = read.wait_for(|done| *done).await;
        };
        tokio::select! {
            () = cancel.cancelled() => return Err(AppError::Interrupted),
            _ = tokio::time::timeout(CONTEXT_READ_WAIT, finished) => {}
        }
    }
    let mut warning = None;
    let record = update_agent_selection_impl(state, agent_id, |current| {
        let selection = merged_selection(current, changes)?;
        let held = state.context.lookup(agent_id);
        if moves_limit(current, changes, &selection) {
            let ContextState::Known(reading) = held else {
                return Err(AppError::ContextReadPending);
            };
            if let Some(size) = reading.and_then(|reading| reading.used_tokens) {
                refuse_reached_limit(current.harness, &selection, size)?;
            }
        } else if selection.model != current.model
            && let ContextState::Known(Some(reading)) = held
            && let Some(size) = reading.used_tokens
        {
            warning = model_switch_warning(current.harness, &selection, size);
        }
        Ok(selection)
    })?;
    state.desktop_sync.roster_changed(project_id);
    Ok(ChangedAgent {
        record: as_reported(record),
        warning,
    })
}

fn merged_selection(
    current: &AgentRecord,
    changes: &SelectionChanges,
) -> Result<AgentSelection, AppError> {
    if let Some(name) = normalize_selection(changes.compaction_limit.0.clone().flatten()) {
        let model = normalize_selection(changes.model.apply(current.model.clone()));
        check_limit_for_model(current.harness, model.as_deref(), &name)?;
    }
    let selection = changes.apply(current)?;
    // A change of the limit alone leaves the effort as it was saved, even one
    // the model does not take.
    if changes.model.0.is_none() && changes.effort.0.is_none() {
        return Ok(selection);
    }
    resolve_mcp_effort(current.harness, selection, changes.effort.0.is_some())
}

/// Refuse a compaction limit a caller names that the agent's model does not
/// accept. A model the tables do not list accepts every one.
fn check_limit_for_model(
    harness: HarnessKind,
    model: Option<&str>,
    name: &str,
) -> Result<(), AppError> {
    let Some(list) = model_list::for_harness(harness) else {
        return Err(AppError::InvalidArgument(format!(
            "{harness} has no compaction limit to set. Leave compaction_limit out."
        )));
    };
    let accepted: Vec<&str> = std::iter::once(AUTO_COMPACTION_LIMIT)
        .chain(
            list.fitting_compaction_limits(model)
                .map(|limit| limit.value.as_str()),
        )
        .collect();
    if accepted.contains(&name) {
        return Ok(());
    }
    let refused = match model {
        Some(id) => format!("Model {id:?} does not accept compaction limit {name:?}."),
        None => format!("{name:?} is not a compaction limit for {harness}."),
    };
    Err(AppError::InvalidArgument(format!(
        "{refused} Accepted values: {}.",
        accepted.join(", ")
    )))
}

/// Whether the caller sets a compaction limit that differs from the one in
/// effect now. Restating the current one changes nothing, so it is not checked.
fn moves_limit(current: &AgentRecord, changes: &SelectionChanges, next: &AgentSelection) -> bool {
    let in_effect = |model: Option<&str>, saved: Option<&str>| {
        model_list::effective_compaction_limit(current.harness, model, saved)
    };
    changes.compaction_limit.0.is_some()
        && in_effect(
            current.model.as_deref(),
            current.compaction_limit.as_deref(),
        ) != in_effect(next.model.as_deref(), next.compaction_limit.as_deref())
}

/// The limit `selection` puts in effect and its tokens, when a conversation of
/// `size` tokens has already reached it.
fn reached_limit(
    harness: HarnessKind,
    selection: &AgentSelection,
    size: u64,
) -> Option<(&'static str, u32)> {
    let model = selection.model.as_deref();
    let name = model_list::effective_compaction_limit(
        harness,
        model,
        selection.compaction_limit.as_deref(),
    )?;
    let tokens = model_list::for_harness(harness)?.compaction_limit_tokens(name, model)?;
    (u64::from(tokens) <= size).then_some((name, tokens))
}

fn refuse_reached_limit(
    harness: HarnessKind,
    selection: &AgentSelection,
    size: u64,
) -> Result<(), AppError> {
    let Some((name, tokens)) = reached_limit(harness, selection, size) else {
        return Ok(());
    };
    let model = selection.model.as_deref();
    let auto = model_list::for_harness(harness).and_then(|list| list.auto_compaction_limit(model));
    // Sizes first, so one with Auto's number is named and not `auto`, whose
    // number changes with the model.
    let lowest = model_list::for_harness(harness)
        .into_iter()
        .flat_map(|list| list.fitting_compaction_limits(model))
        .map(|limit| (limit.tokens, limit.value.as_str()))
        .chain(auto.map(|tokens| (tokens, AUTO_COMPACTION_LIMIT)))
        .filter(|(tokens, _)| u64::from(*tokens) > size)
        .min_by_key(|(tokens, _)| *tokens);
    let next = match lowest {
        Some((_, lowest)) => format!("The lowest limit that can be set now is {lowest}."),
        None if auto.is_none() => {
            "No size is larger, so only auto can be set until the agent is compacted \
             (compact_agent)."
                .to_owned()
        }
        None => "No limit is larger, so compact the agent first (compact_agent).".to_owned(),
    };
    Err(AppError::InvalidArgument(format!(
        "Compaction limit {name} is {} tokens, which is not larger than the conversation's \
         current size of {} tokens. {next} Nothing changed.",
        grouped(tokens.into()),
        grouped(size)
    )))
}

fn model_switch_warning(
    harness: HarnessKind,
    selection: &AgentSelection,
    size: u64,
) -> Option<String> {
    let (_, tokens) = reached_limit(harness, selection, size)?;
    let model = selection
        .model
        .as_deref()
        .unwrap_or("the harness's default model");
    Some(format!(
        "The conversation is {} tokens and the compaction limit on {model} is {}, so {harness} \
         may replace older messages with a summary on the next message.",
        grouped(size),
        grouped(tokens.into())
    ))
}

/// `n` with a comma between each group of three digits.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub(crate) const REASONING_EFFORT_ORDER: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

const CODEX_MCP_RESTRICTED_EFFORTS: &[&str] = &["persistent"];

pub(crate) fn mcp_effort_is_restricted(harness: HarnessKind, effort: &str) -> bool {
    harness == HarnessKind::Codex && CODEX_MCP_RESTRICTED_EFFORTS.contains(&effort)
}

fn provider_efforts(harness: HarnessKind, id: &str) -> Result<Option<&'static [String]>, AppError> {
    let catalog_error =
        |error| AppError::Internal(format!("cannot read the {harness} model catalog: {error}"));
    Ok(match harness {
        HarnessKind::ClaudeCode => model_list::claude_code()
            .map_err(catalog_error)?
            .efforts_for(model_list::claude_base_model_id(id)),
        HarnessKind::Codex => model_list::codex().map_err(catalog_error)?.efforts_for(id),
        HarnessKind::Antigravity => model_catalog::catalog()
            .map_err(catalog_error)?
            .callable_model(id)
            .map(|model| model.efforts.as_deref().unwrap_or_default()),
        _ => None,
    })
}

fn resolve_mcp_effort(
    harness: HarnessKind,
    mut selection: AgentSelection,
    explicit: bool,
) -> Result<AgentSelection, AppError> {
    selection.model = normalize_selection(selection.model);
    selection.effort = normalize_selection(selection.effort);
    let (Some(id), Some(effort)) = (selection.model.as_deref(), selection.effort.as_deref()) else {
        return Ok(selection);
    };
    let Some(provider) = provider_efforts(harness, id)? else {
        return Ok(selection);
    };
    if provider.is_empty() {
        if explicit {
            return Err(AppError::InvalidArgument(format!(
                "Model {id:?} takes no effort level."
            )));
        }
        selection.effort = None;
        return Ok(selection);
    }
    let accepted: Vec<&str> = provider
        .iter()
        .map(String::as_str)
        .filter(|level| !mcp_effort_is_restricted(harness, level))
        .collect();
    if accepted.contains(&effort) {
        return Ok(selection);
    }
    if explicit {
        if provider.iter().any(|level| level == effort) {
            return Err(AppError::InvalidArgument(format!(
                "Switchboard restricts effort {effort:?} for model {id:?} over MCP. Accepted levels: {}.",
                accepted.join(", ")
            )));
        }
        return Err(AppError::InvalidArgument(format!(
            "Model {id:?} does not accept effort {effort:?}. Accepted levels: {}.",
            accepted.join(", ")
        )));
    }
    let order = if harness == HarnessKind::Antigravity {
        &EFFORT_LEVELS[..]
    } else {
        REASONING_EFFORT_ORDER
    };
    let prefix_len = order
        .iter()
        .position(|level| *level == effort)
        .map_or(0, |i| i + 1);
    selection.effort = order[..prefix_len]
        .iter()
        .rev()
        .chain(order)
        .find(|level| accepted.contains(level))
        .or_else(|| accepted.first())
        .map(|&level| level.to_owned());
    Ok(selection)
}

/// What a dismissed run was, returned and logged because dismissal removes
/// the window's record of why the run failed.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DismissedRun {
    pub run_id: Uuid,
    pub workflow: String,
    /// `failed` or `interrupted`.
    pub status: &'static str,
    pub step: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Delete a failed or interrupted run's status file, which otherwise blocks
/// every further workflow in the project. Refuses a live run, and a run whose
/// file classifies as anything else: a run leaves the live registry before
/// retention deletes a completed run's file, so for a moment a completed run
/// is neither live nor held, and "not live" alone would let that file go.
pub fn dismiss_workflow_run(
    state: &AppState,
    project_id: ProjectId,
    run_id: Uuid,
) -> Result<DismissedRun, AppError> {
    open_project_impl(state, project_id)?;
    if lock(&state.workflow_runs).contains_key(&run_id) {
        return Err(AppError::WorkflowRunActive { run_id });
    }
    let project = lock(&state.projects)
        .get(&project_id)
        .cloned()
        .ok_or(AppError::ProjectNotLoaded(project_id))?;
    let records = read_run_files(&project.runs_dir())
        .into_iter()
        .find(|(id, _)| *id == run_id)
        .map(|(_, records)| records)
        .ok_or(AppError::WorkflowRunNotFound { run_id })?;
    let info = classify_run_file(run_id, &records).ok_or_else(|| {
        AppError::InvalidArgument(format!(
            "workflow run {run_id} is not failed or interrupted, so there is nothing to dismiss"
        ))
    })?;
    abandon_workflow_run_impl(state, project_id, run_id)?;
    tracing::info!(
        %project_id,
        %run_id,
        workflow = %info.workflow,
        status = info.status,
        step = info.step,
        reason = ?info.reason,
        "workflow run dismissed"
    );
    state.desktop_sync.runs_changed(project_id);
    Ok(DismissedRun {
        run_id,
        workflow: info.workflow,
        status: info.status,
        step: info.step,
        reason: info.reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Args {
        #[serde(default)]
        model: SelectionChange,
    }

    #[test]
    fn omitted_null_and_value_decode_to_unchanged_reset_and_set() {
        let omitted: Args = serde_json::from_str("{}").unwrap();
        assert_eq!(omitted.model, SelectionChange::unchanged());
        assert_eq!(
            omitted.model.apply(Some("opus".to_owned())).as_deref(),
            Some("opus")
        );
        let null: Args = serde_json::from_str(r#"{"model": null}"#).unwrap();
        assert_eq!(null.model, SelectionChange::reset());
        assert_eq!(null.model.apply(Some("opus".to_owned())), None);
        let set: Args = serde_json::from_str(r#"{"model": "haiku"}"#).unwrap();
        assert_eq!(set.model, SelectionChange::set("haiku"));
        assert_eq!(
            set.model.apply(Some("opus".to_owned())).as_deref(),
            Some("haiku")
        );
    }

    #[test]
    fn a_compaction_limit_change_keeps_resets_or_sets() {
        let record = |harness: &str, saved: &str| -> AgentRecord {
            serde_json::from_str(&format!(
                r#"{{"id":"019e2c5f-aaaa-7000-8000-000000000001","project_id":"019e2c5f-bbbb-7000-8000-000000000002","name":"a","harness":"{harness}","session_locator":null,"compaction_limit":{saved},"created_at":"2026-05-15T12:30:45Z"}}"#
            ))
            .unwrap()
        };
        let claude = record("claude_code", r#""500k""#);
        let antigravity = record("antigravity", "null");
        for (changes, on_claude, on_antigravity) in [
            ("{}", "500k", None),
            (r#"{"compaction_limit": null}"#, "auto", None),
            (r#"{"compaction_limit": "  "}"#, "auto", None),
            (r#"{"compaction_limit": "300k"}"#, "300k", Some("300k")),
        ] {
            let parsed: SelectionChanges = serde_json::from_str(changes).unwrap();
            assert_eq!(
                parsed.apply(&claude).unwrap().compaction_limit.as_deref(),
                Some(on_claude),
                "{changes}"
            );
            assert_eq!(
                parsed
                    .apply(&antigravity)
                    .unwrap()
                    .compaction_limit
                    .as_deref(),
                on_antigravity,
                "{changes}: a name reaches core, which refuses it"
            );
        }
    }

    fn selection_with_model_and_effort(model: &str, effort: Option<&str>) -> AgentSelection {
        AgentSelection {
            model: Some(model.to_owned()),
            effort: effort.map(str::to_owned),
            ..AgentSelection::default()
        }
    }

    #[test]
    fn mcp_effort_rules_cover_every_callable_model_and_rank() {
        const RANKED: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
        let catalog = model_catalog::catalog().unwrap();
        for model in catalog.callable_models() {
            let accepted = model.efforts.as_deref().unwrap_or_default();
            for (rank, level) in RANKED.into_iter().enumerate() {
                let selection = selection_with_model_and_effort(&model.value, Some(level));
                let explicit =
                    resolve_mcp_effort(HarnessKind::Antigravity, selection.clone(), true);
                if accepted.iter().any(|effort| effort == level) {
                    assert_eq!(explicit.unwrap(), selection);
                } else {
                    let error = explicit.unwrap_err();
                    let AppError::InvalidArgument(message) = error else {
                        panic!(
                            "expected invalid_argument for {} at {level}: {error}",
                            model.value
                        );
                    };
                    if accepted.is_empty() {
                        assert_eq!(
                            message,
                            format!("Model {:?} takes no effort level.", model.value)
                        );
                    } else {
                        assert!(
                            message
                                .ends_with(&format!("Accepted levels: {}.", accepted.join(", "))),
                            "{message}"
                        );
                    }
                }

                let expected = RANKED[..=rank]
                    .iter()
                    .copied()
                    .rfind(|candidate| accepted.iter().any(|effort| effort == candidate))
                    .or_else(|| {
                        RANKED
                            .into_iter()
                            .find(|candidate| accepted.iter().any(|effort| effort == candidate))
                    });
                let inherited =
                    resolve_mcp_effort(HarnessKind::Antigravity, selection, false).unwrap();
                assert_eq!(
                    inherited.effort.as_deref(),
                    expected,
                    "{} at {level}",
                    model.value
                );
            }
        }
    }

    #[test]
    fn mcp_effort_unranked_inheritance_uses_the_lowest_level_and_clear_stays_unset() {
        for (input, explicit, expected) in [
            (Some("unranked"), false, Some("low")),
            (Some("  "), true, None),
            (None, false, None),
        ] {
            let selection = selection_with_model_and_effort("gemini-4-carbon", input);
            let resolved =
                resolve_mcp_effort(HarnessKind::Antigravity, selection, explicit).unwrap();
            assert_eq!(resolved.effort.as_deref(), expected);
        }
    }

    #[test]
    fn mcp_effort_does_not_validate_against_unknown_or_retired_models() {
        for id in ["custom-model", "gemini-4-argon"] {
            let selection = selection_with_model_and_effort(id, Some("max"));
            for explicit in [false, true] {
                assert_eq!(
                    resolve_mcp_effort(HarnessKind::Antigravity, selection.clone(), explicit)
                        .unwrap(),
                    selection
                );
            }
        }
    }

    #[test]
    fn mcp_distinguishes_codex_product_restrictions_from_provider_support() {
        let model = "gpt-6.3-astra";
        let selection = selection_with_model_and_effort(model, Some("persistent"));
        assert!(
            provider_efforts(HarnessKind::Codex, model)
                .unwrap()
                .unwrap()
                .iter()
                .any(|effort| effort == "persistent")
        );
        let explicit = resolve_mcp_effort(HarnessKind::Codex, selection.clone(), true);
        if mcp_effort_is_restricted(HarnessKind::Codex, "persistent") {
            assert!(matches!(
                explicit,
                Err(AppError::InvalidArgument(message))
                    if message == "Switchboard restricts effort \"persistent\" for model \"gpt-6.3-astra\" over MCP. Accepted levels: low, medium, high, xhigh, max, ultra."
            ));
            let inherited = resolve_mcp_effort(HarnessKind::Codex, selection, false).unwrap();
            assert_eq!(inherited.effort.as_deref(), Some("low"));
        } else {
            assert_eq!(explicit.unwrap(), selection);
        }
    }
}
