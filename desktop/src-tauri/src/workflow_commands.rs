//! App-side workflow command surface: discovery (`list`), invocation
//! (`validate` + `invoke`), live control (`cancel`), and crash/failure recovery
//! (`list_workflow_runs` + `abandon`), plus the production glue the interpreter
//! needs — a [`DispatchFactoryProvider`] backed by `AppState` and a
//! [`ProgressSink`] that mirrors run progress onto the project-scoped
//! `workflow:<project-id>` channel and into the in-memory active-run registry.
//!
//! The interpreter ([`crate::workflow`]) is the pure conductor; this module is
//! where it meets `AppState`: building per-agent dispatch factories, spawning the
//! run on a background task, and applying the retention policy on terminal.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use switchboard_core::name::canonicalize_for_uniqueness;
use switchboard_core::{AgentId, AgentRecord, Project, ProjectId, SendId};
use switchboard_dispatcher::{DispatchContextFactory, Dispatcher, EventEmitter};
use switchboard_harness::MessageId;
use switchboard_prompts::{
    PromptArgument, PromptId, PromptResolutionSnapshot, PromptService, ProviderStatus,
};
use switchboard_workflow::{
    InputType, InputValue, RecipientRef, RunRecord, RunStatus, ScopeValue, Step, TerminalStatus,
    Workflow, WorkflowError, WorkflowStepInfo, bind_invocation, builtin_workflow,
    builtin_workflow_content, builtin_workflows, parse_workflow, step_display,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::commands::adapter_for;
use crate::dispatch_context::ProjectDispatchContextFactory;
use crate::error::AppError;
use crate::ops::ledger::SendLedger;
use crate::state::{ActiveRun, AppState, RunSnapshot, WorkflowSendOrigin, lock};
use crate::workflow::{
    DispatchEnd, DispatchFactoryProvider, ProgressSink, ResolvedRecipient, StepResolution,
    WorkflowProgress, WorkflowRun,
};

/// The project-scoped progress channel name. The frontend subscribes once per
/// loaded project (not per run); the payload's `run_id` disambiguates a project's
/// concurrent runs.
#[must_use]
pub fn progress_channel(project_id: ProjectId) -> String {
    format!("workflow:{project_id}")
}

/// Builds a per-send [`DispatchContextFactory`] for each agent a run may target.
/// Constructed at invoke from the run's project roster. An agent on an unsupported
/// harness is **omitted** (not a hard failure), so `factory_for` returns `None`
/// for it — the interpreter turns that into a clean step failure on the step that
/// targets it, and a workflow that doesn't target it runs fine. (Failing the
/// whole invoke on one such agent would block *every* workflow in the project,
/// even ones unrelated to it.) Each factory still reads `agents_by_id` live at
/// `build()` time, so a runtime-captured session locator is honored on the next
/// turn — this provider does not freeze that.
pub struct ProjectDispatchFactoryProvider {
    factories: HashMap<AgentId, Arc<dyn DispatchContextFactory>>,
    /// What `preflight` needs to run the app layer's pre-dispatch policy without
    /// the interpreter holding `AppState`. Captured at construction: the run's
    /// bound agents and their project don't change mid-run, and the dispatcher
    /// is the live authority for "is a turn running".
    dispatcher: Arc<Dispatcher>,
    project: Project,
    roster: Vec<AgentRecord>,
    agents_by_id: Arc<Mutex<HashMap<AgentId, AgentRecord>>>,
    home_dir: PathBuf,
    /// Agents the window reported it cannot listen to. A step resolving to
    /// one is refused at dispatch — the authoritative point, because a step
    /// may name its agent through any template expression (`{{ worker |
    /// lower }}`), which only the interpreter resolves.
    unheard: Vec<AgentId>,
    /// Where each send step is recorded before it dispatches, so `wait_send`,
    /// `read_reply`, and `cancel_send` follow a workflow's sends as they
    /// do the agent tools' own.
    ledger: Arc<SendLedger>,
    /// Who started the run, recorded per send as it starts: the cancel tools
    /// refuse a reply in a run the user started from the window.
    send_origins: Arc<Mutex<HashMap<SendId, WorkflowSendOrigin>>>,
    through_agent_access: bool,
}

impl ProjectDispatchFactoryProvider {
    /// Build a factory for every supported-harness agent in `roster` (the run's
    /// project roster, a superset of the agents the run actually targets).
    ///
    /// `generation` must be the lifecycle generation as of the moment `project`
    /// was read — passed in rather than sampled here, so every factory carries
    /// the era its `project` snapshot belongs to. These factories outlive the
    /// invocation and drive every step of the run, so a generation resampled
    /// here would let each of them compare a stale project against a fresh
    /// counter for the whole run's duration.
    #[must_use]
    pub fn new(
        state: &AppState,
        project: &Project,
        roster: &[AgentRecord],
        home_dir: &Path,
        generation: u64,
    ) -> Self {
        let mut factories: HashMap<AgentId, Arc<dyn DispatchContextFactory>> = HashMap::new();
        for agent in roster {
            let Ok(adapter) = adapter_for(state, agent) else {
                tracing::warn!(
                    agent = %agent.id,
                    harness = ?agent.harness,
                    "omitting agent from workflow dispatch — no adapter for its harness"
                );
                continue;
            };
            let factory = ProjectDispatchContextFactory::new(
                project.clone(),
                agent.clone(),
                adapter,
                crate::dispatch_context::DispatchDeps {
                    base_emitter: Arc::clone(&state.emitter),
                    needs_session_meta: Arc::clone(&state.needs_session_meta),
                    agents_by_id: Arc::clone(&state.agents_by_id),
                    registry_write: Arc::clone(&state.registry_write),
                    dispatcher: Arc::downgrade(&state.dispatcher),
                    home_dir: home_dir.to_path_buf(),
                    lock_root: state.lock_root.clone(),
                    project_generation: Arc::clone(&state.project_generation),
                    generation_at_capture: generation,
                    preferences: Arc::clone(&state.preferences),
                    own_mcp_port: Arc::clone(&state.own_mcp_port),
                    intake: state.intake.clone(),
                },
            );
            factories.insert(
                agent.id,
                Arc::new(factory) as Arc<dyn DispatchContextFactory>,
            );
        }
        Self {
            factories,
            dispatcher: Arc::clone(&state.dispatcher),
            project: project.clone(),
            roster: roster.to_vec(),
            agents_by_id: Arc::clone(&state.agents_by_id),
            home_dir: home_dir.to_path_buf(),
            unheard: Vec::new(),
            ledger: Arc::clone(&state.ledger),
            send_origins: Arc::clone(&state.workflow_send_origins),
            through_agent_access: false,
        }
    }

    /// Refuse dispatch to these agents (see [`Self::unheard`]).
    #[must_use]
    pub fn with_unheard(mut self, unheard: Vec<AgentId>) -> Self {
        self.unheard = unheard;
        self
    }

    /// The run was started through the agent tools, so an orchestrator may
    /// cancel its replies.
    #[must_use]
    pub fn with_agent_access(mut self, through_agent_access: bool) -> Self {
        self.through_agent_access = through_agent_access;
        self
    }
}

impl DispatchFactoryProvider for ProjectDispatchFactoryProvider {
    /// Refuse to materialize a fork while its parent is mid-turn — the same
    /// policy `send_message_impl` applies to manual sends, reached here through
    /// the seam because workflow steps dispatch without passing through that
    /// function. Without it, a step targeting a fork whose first turn failed
    /// could branch from a working parent and inherit a synthesized
    /// "No response requested." placeholder instead of its real answer.
    fn preflight(
        &self,
        agent_id: AgentId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async move {
            let Some(agent) = self.roster.iter().find(|a| a.id == agent_id) else {
                // Not a bound agent of this run; `factory_for` reports it.
                return Ok(());
            };
            if self.unheard.contains(&agent_id) {
                return Err(format!(
                    "the desktop window cannot listen to {}'s events, so this step was not \
                     sent — it would have run where nobody could see it",
                    agent.name
                ));
            }
            // One shared policy, not a second copy — the two used to be written
            // independently and their refusal text had already drifted apart.
            match crate::commands::busy_fork_source(
                &self.agents_by_id,
                &self.dispatcher,
                agent,
                &self.project.directory,
                &self.home_dir,
            )
            .await
            {
                Some(parent) => Err(AppError::ForkSourceBusy { name: parent.name }.to_string()),
                None => Ok(()),
            }
        })
    }

    fn factory_for(&self, agent_id: AgentId) -> Option<Arc<dyn DispatchContextFactory>> {
        self.factories.get(&agent_id).cloned()
    }

    /// Record the send's owner, then its ledger entry, every recipient not yet
    /// offered: the owner first, so a cancel that finds the entry also finds
    /// whose run it is.
    fn send_starting(&self, send_id: SendId, recipients: &[AgentId]) {
        lock(&self.send_origins).insert(
            send_id,
            WorkflowSendOrigin {
                project_id: self.project.id,
                through_agent_access: self.through_agent_access,
            },
        );
        self.ledger.register_send(
            send_id,
            self.project.id,
            recipients,
            CancellationToken::new(),
        );
    }

    /// The ledger mints the id and marks the recipient accepted before the
    /// dispatcher sees it, so the turn's first event finds the entry. Once
    /// `cancel_send` has stopped the send, or any one of its replies (which
    /// ends the run), nobody else is offered it; [`Self::send_finished`] marks
    /// those left cancelled. An entry the ledger no longer holds is no reason to
    /// stop the step: the message goes out under a fresh id, unfollowed.
    fn admit(&self, send_id: SendId, agent_id: AgentId) -> Option<MessageId> {
        if self.ledger.any_cancel_requested(send_id) {
            return None;
        }
        Some(
            self.ledger
                .mark_accepted(send_id, agent_id)
                .unwrap_or_else(Uuid::now_v7),
        )
    }

    /// A busy agent is recorded as refused.
    fn offered(&self, send_id: SendId, agent_id: AgentId, accepted: bool) {
        if !accepted {
            self.ledger.mark_rejected(
                send_id,
                agent_id,
                crate::ops::error_code::AGENT_BUSY,
                "the agent was busy: workflow steps fail fast on contention",
            );
        }
    }

    /// A cancel of the send, or of any of its replies, as the ledger recorded
    /// it from `cancel_send`.
    fn send_cancelled(&self, send_id: SendId) -> bool {
        self.ledger.any_cancel_requested(send_id)
    }

    /// Recipients never offered the message, by the engine's one decision
    /// about why the step stopped: refused with the reason when it could not
    /// get the message ready; cancelled when a cancel stopped it; otherwise
    /// `not_dispatched`, since an earlier recipient was busy.
    fn send_finished(&self, send_id: SendId, end: DispatchEnd<'_>) {
        match end {
            DispatchEnd::NotReady(reason) => self.ledger.reject_undispatched(
                send_id,
                crate::ops::error_code::WORKFLOW_STEP_FAILED,
                reason,
            ),
            DispatchEnd::Cancelled => self.ledger.cancel_undispatched(send_id),
            DispatchEnd::Ran => {}
        }
        self.ledger.settle(send_id);
    }
}

/// The `workflow:<project-id>` event payload. Carries orchestration state only —
/// **no agent output text** (§3); the turns stream on `agent:<id>` and render in
/// the transcript. `step` is the zero-based index of the step in progress.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkflowProgressPayload {
    pub run_id: String,
    pub workflow: String,
    pub step: usize,
    pub total: usize,
    /// `running` while live; a terminal status at the end. Typed so the
    /// in-process reader of this channel (the send ledger) and the writer
    /// share one vocabulary.
    pub status: WorkflowProgressStatus,
    /// The failure reason on a failed terminal, else `None`.
    pub reason: Option<String>,
    /// The step's label, from the run's step info.
    #[serde(default)]
    pub label: Option<String>,
    /// The step's agents as the engine resolved them, once it has, so a
    /// reader knows whose reply to read without the workflow's definition.
    #[serde(default)]
    pub recipients: Vec<ResolvedRecipient>,
    /// The send a send step made, once it has dispatched.
    #[serde(default)]
    pub send_id: Option<uuid::Uuid>,
}

/// A step's label from the run's step info; `None` for an unknown step.
#[must_use]
pub fn step_label(steps: &[WorkflowStepInfo], step: usize) -> Option<String> {
    steps.get(step).map(|info| info.label.clone())
}

/// The run's state as the progress channel carries it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkflowProgressStatus {
    Running,
    Complete,
    Cancelled,
    Failed,
}

/// The production [`ProgressSink`]: mirrors the interpreter's live progress onto
/// the project-scoped channel and updates the active-run registry's step
/// snapshot, so `list_workflow_runs` reports a live run's step without re-reading
/// disk. Lives on the run's `'static` background task.
pub struct ChannelProgressSink {
    run_id: uuid::Uuid,
    project_id: ProjectId,
    workflow: String,
    total_steps: usize,
    emitter: Arc<dyn EventEmitter>,
    workflow_runs: Arc<Mutex<HashMap<uuid::Uuid, ActiveRun>>>,
}

impl ChannelProgressSink {
    pub fn new(
        run_id: uuid::Uuid,
        project_id: ProjectId,
        workflow: String,
        total_steps: usize,
        emitter: Arc<dyn EventEmitter>,
        workflow_runs: Arc<Mutex<HashMap<uuid::Uuid, ActiveRun>>>,
    ) -> Self {
        Self {
            run_id,
            project_id,
            workflow,
            total_steps,
            emitter,
            workflow_runs,
        }
    }
}

impl ProgressSink for ChannelProgressSink {
    fn emit(&self, event: WorkflowProgress) {
        // Update the live registry snapshot (step granularity) for step-start
        // events; the entry is still present at terminal (the owning task removes
        // it only after `execute()` returns). Tail-leaf lock, no await held.
        let (step, status, reason) = match event {
            WorkflowProgress::Started { .. } => (0, WorkflowProgressStatus::Running, None),
            WorkflowProgress::StepStarted { step_index } => {
                if let Some(run) = lock(&self.workflow_runs).get_mut(&self.run_id) {
                    run.snapshot.current_step = step_index;
                }
                (step_index, WorkflowProgressStatus::Running, None)
            }
            WorkflowProgress::StepResolved {
                step_index,
                recipients,
                send_id,
            } => {
                if let Some(run) = lock(&self.workflow_runs).get_mut(&self.run_id) {
                    run.resolved.insert(
                        step_index,
                        StepResolution {
                            recipients,
                            send_id,
                        },
                    );
                }
                (step_index, WorkflowProgressStatus::Running, None)
            }
            // Report the actual terminal step so the live indicator matches what
            // `list_workflow_runs` reports after a refresh: the failing step on a
            // failure, else the latest step the run reached (from the snapshot,
            // still present here — the owning task removes the entry only after
            // `execute()` returns).
            WorkflowProgress::Terminal {
                status,
                failed_step,
                reason,
            } => {
                let step = failed_step.unwrap_or_else(|| {
                    lock(&self.workflow_runs)
                        .get(&self.run_id)
                        .map_or(0, |run| run.snapshot.current_step)
                });
                (step, terminal_status_str(status), reason)
            }
        };
        let (label, resolution) = {
            let runs = lock(&self.workflow_runs);
            runs.get(&self.run_id).map_or((None, None), |run| {
                (
                    step_label(&run.steps, step),
                    run.resolved.get(&step).cloned(),
                )
            })
        };
        let resolution = resolution.unwrap_or_default();
        let payload = WorkflowProgressPayload {
            run_id: self.run_id.to_string(),
            workflow: self.workflow.clone(),
            step,
            total: self.total_steps,
            status,
            reason,
            label,
            recipients: resolution.recipients,
            send_id: resolution.send_id,
        };
        self.emitter.emit(
            &progress_channel(self.project_id),
            serde_json::to_value(payload).unwrap_or(serde_json::Value::Null),
        );
    }
}

fn terminal_status_str(status: TerminalStatus) -> WorkflowProgressStatus {
    match status {
        TerminalStatus::Complete => WorkflowProgressStatus::Complete,
        TerminalStatus::Cancelled => WorkflowProgressStatus::Cancelled,
        // `Failed` and the `#[non_exhaustive]` catch-all both degrade to failed
        // rather than failing the build on a future variant.
        _ => WorkflowProgressStatus::Failed,
    }
}

// --- Wire types --------------------------------------------------------------

/// One declared input as the invocation form needs it: name, base type, whether
/// it's optional, and its description (in declaration order).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowInputInfo {
    pub name: String,
    /// `"agent"` | `"agent_list"` | `"text"` | `"text_list"`.
    pub ty: String,
    pub optional: bool,
    pub description: Option<String>,
}

/// A workflow as the menu/list shows it: parsed metadata **or** a parse error,
/// plus the read-only/built-in flag and the up-front `invocable` flag.
#[derive(Debug, Clone, Serialize)]
pub struct WorkflowListing {
    pub name: String,
    pub is_builtin: bool,
    /// `None` when `parse_error` is set (a malformed directory file).
    pub description: Option<String>,
    pub inputs: Vec<WorkflowInputInfo>,
    /// False when the workflow uses a gated step (`pause_for_user`/`for_each`),
    /// so the UI can disable invoke up front.
    pub invocable: bool,
    /// The parse error for a malformed directory file; `None` otherwise.
    pub parse_error: Option<String>,
}

/// A run as the indicator shows it. `status` is `"running"` (live),
/// `"failed"` (retained terminal), or `"interrupted"` (no terminal, not live).
#[derive(Debug, Clone, Serialize)]
pub struct WorkflowRunInfo {
    pub run_id: String,
    pub workflow: String,
    pub step: usize,
    pub total: usize,
    pub status: &'static str,
    pub reason: Option<String>,
    /// Per-step display info for the live progress view. **Resolved** recipients
    /// (concrete agent names) for a live run, sourced from the registry; *declared*
    /// recipients for a disk-sourced failed/interrupted run, reconstructed from the
    /// run file's snapshot (no binding snapshot is journaled). May be empty for a
    /// legacy run file written before the snapshot existed.
    pub steps: Vec<WorkflowStepInfo>,
}

/// Resolve a declared step snapshot's recipients against the invocation's bindings,
/// for the live progress view. A `Slot { input }` expands to one `Literal` per
/// bound agent name (a single `agent` → one, an `[agent]` → the list); an unbound
/// slot is left as-is. `Literal` references pass through unchanged.
fn resolve_step_display(
    declared: &[WorkflowStepInfo],
    bound: &BTreeMap<String, ScopeValue>,
) -> Vec<WorkflowStepInfo> {
    let resolve = |refs: &[RecipientRef]| -> Vec<RecipientRef> {
        refs.iter()
            .flat_map(|r| match r {
                RecipientRef::Slot { input } => match bound.get(input) {
                    Some(ScopeValue::Text(name)) => {
                        vec![RecipientRef::Literal { name: name.clone() }]
                    }
                    Some(ScopeValue::List(names)) => names
                        .iter()
                        .map(|name| RecipientRef::Literal { name: name.clone() })
                        .collect(),
                    None => vec![r.clone()],
                },
                RecipientRef::Literal { .. } => vec![r.clone()],
            })
            .collect()
    };
    declared
        .iter()
        .map(|s| WorkflowStepInfo {
            kind: s.kind,
            label: s.label.clone(),
            description: s.description.clone(),
            prompt: s.prompt.clone(),
            recipients: resolve(&s.recipients),
            feeds_from: resolve(&s.feeds_from),
        })
        .collect()
}

fn input_type_str(ty: InputType) -> &'static str {
    match ty {
        InputType::Agent => "agent",
        InputType::AgentList => "agent_list",
        InputType::Text => "text",
        InputType::TextList => "text_list",
    }
}

fn input_infos(workflow: &Workflow) -> Vec<WorkflowInputInfo> {
    workflow
        .inputs
        .iter()
        .map(|i| WorkflowInputInfo {
            name: i.name.clone(),
            ty: input_type_str(i.ty).to_owned(),
            optional: i.optional,
            description: i.description.clone(),
        })
        .collect()
}

fn builtin_listing(workflow: &Workflow) -> WorkflowListing {
    WorkflowListing {
        name: workflow.name.clone(),
        is_builtin: true,
        description: Some(workflow.description.clone()),
        inputs: input_infos(workflow),
        invocable: workflow.gated_step_kind().is_none(),
        parse_error: None,
    }
}

// --- list --------------------------------------------------------------------

/// All workflows: the read-only built-in library (governed by the `show_builtin_workflows`
/// preference) merged with the user-global workflows folder's own `*.{yaml,yml}`
/// files. User-global — the same set is available from every project. A malformed
/// file surfaces its parse error in place rather than failing the whole list;
/// built-ins, being baked-in, never produce a parse error.
pub fn list_workflows_impl(state: &AppState) -> Vec<WorkflowListing> {
    let mut out = Vec::new();
    if lock(&state.preferences).show_builtin_workflows {
        out.extend(builtin_workflows().iter().map(builtin_listing));
    }
    if let Some(dir) = state.workflows_dir.as_deref() {
        out.extend(user_workflow_listings(dir));
    }
    out
}

/// Scan the user-global workflows folder's `*.{yaml,yml}` files into listings
/// (parsed metadata or the parse error), one entry per file.
fn user_workflow_listings(workflows_dir: &Path) -> Vec<WorkflowListing> {
    let mut listings = Vec::new();
    for (stem, content) in read_workflow_files(workflows_dir) {
        match parse_workflow(&stem, &content) {
            Ok(workflow) => listings.push(WorkflowListing {
                name: workflow.name.clone(),
                is_builtin: false,
                description: Some(workflow.description.clone()),
                inputs: input_infos(&workflow),
                invocable: workflow.gated_step_kind().is_none(),
                parse_error: None,
            }),
            Err(e) => listings.push(WorkflowListing {
                name: stem,
                is_builtin: false,
                description: None,
                inputs: Vec::new(),
                invocable: false,
                parse_error: Some(e.to_string()),
            }),
        }
    }
    listings
}

/// `(file_stem, content)` for every `*.{yaml,yml}` file in `dir`, sorted by stem.
/// A missing dir yields nothing; an unreadable file is skipped with a warning.
fn read_workflow_files(dir: &Path) -> Vec<(String, String)> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "cannot read workflows directory");
            return Vec::new();
        }
    };
    let mut files: Vec<(String, String)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"))
        })
        .filter_map(|path| {
            let stem = path.file_stem()?.to_string_lossy().into_owned();
            match std::fs::read_to_string(&path) {
                Ok(content) => Some((stem, content)),
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "skipping unreadable workflow file");
                    None
                }
            }
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

// --- resolution + validation -------------------------------------------------

/// The agent roster (records) for a project, from the register cache.
fn roster_for_project(state: &AppState, project_id: ProjectId) -> Vec<AgentRecord> {
    lock(&state.agents_by_id)
        .values()
        .filter(|r| r.project_id == project_id)
        .cloned()
        .collect()
}

/// A run's project, lifecycle generation, and roster, taken at one instant.
///
/// **One acquisition, three values, for the same reason as
/// [`crate::commands::capture_dispatch_snapshot`]** — and with one addition the
/// manual send path does not need: every roster record here is frozen into a
/// `ProjectDispatchContextFactory` that drives the *whole run*, so a roster read
/// after a lifecycle bump builds factories from records the eviction already
/// dropped, each pairing a stale project with a fresh counter that then validates
/// itself. Returning all three together means a caller holding one has nothing to
/// reach for.
///
/// Nothing on this path already holds `registry_write`, so taking it here is
/// safe; `begin_maintenance` holds the same lock across its evict-and-bump, which
/// is what makes the exclusion real.
fn capture_run_snapshot(
    state: &AppState,
    project_id: ProjectId,
) -> Result<RunSnapshotCapture, AppError> {
    let _write = lock(&state.registry_write);
    let project = lock(&state.projects)
        .get(&project_id)
        .cloned()
        .ok_or(AppError::ProjectNotLoaded(project_id))?;
    let generation = crate::commands::project_generation(state, project_id);
    let deletions = lock(&state.agent_removals).deletions(project_id);
    Ok((
        project,
        generation,
        roster_for_project(state, project_id),
        deletions,
    ))
}

/// A run's view of its project from one instant under `registry_write`: the
/// project, its generation, its roster, and the count of agents deleted from
/// it as of that roster (registration refuses the run if the count has moved).
type RunSnapshotCapture = (Project, u64, Vec<AgentRecord>, u64);

/// The user-global workflows directory, or a clear error if no config dir was
/// resolved (an exotic host with no home).
fn workflows_dir(state: &AppState) -> Result<&Path, AppError> {
    state
        .workflows_dir
        .as_deref()
        .ok_or(AppError::WorkflowsDirUnavailable)
}

/// Re-read and parse the named workflow snapshot: a built-in from the library, or
/// a user-global directory file (re-read once at invoke, never per step).
pub(crate) fn snapshot_workflow(
    state: &AppState,
    name: &str,
    is_builtin: bool,
) -> Result<Workflow, AppError> {
    // A name, never a path: joined to the workflows folder below, "../x" or
    // an absolute path would read any YAML file on the Mac as a workflow.
    let mut parts = Path::new(name).components();
    if !matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) {
        return Err(AppError::InvalidArgument(format!(
            "{name:?} is not a workflow name: list_workflows shows the names"
        )));
    }
    if is_builtin {
        return builtin_workflow(name).ok_or_else(|| {
            if user_workflow_exists(state, name) {
                AppError::InvalidArgument(format!(
                    "{name:?} is not a built-in workflow but one of the user's: pass is_builtin false"
                ))
            } else {
                AppError::WorkflowNotFound {
                    name: name.to_owned(),
                }
            }
        });
    }
    let dir = workflows_dir(state)?;
    for ext in ["yaml", "yml"] {
        let path = dir.join(format!("{name}.{ext}"));
        if path.exists() {
            let content =
                std::fs::read_to_string(&path).map_err(|source| AppError::WorkflowCopyIo {
                    path: path.clone(),
                    source,
                })?;
            return Ok(parse_workflow(name, &content)?);
        }
    }
    if builtin_workflow(name).is_some() {
        return Err(AppError::InvalidArgument(format!(
            "{name:?} is a built-in workflow: pass is_builtin true"
        )));
    }
    Err(AppError::WorkflowNotFound {
        name: name.to_owned(),
    })
}

/// Whether the user's workflows folder holds `name`.
fn user_workflow_exists(state: &AppState, name: &str) -> bool {
    workflows_dir(state).is_ok_and(|dir| {
        ["yaml", "yml"]
            .iter()
            .any(|ext| dir.join(format!("{name}.{ext}")).exists())
    })
}

// --- prompt-schema resolution + binding classification -----------------------
//
// A workflow step names its prompt as a hardcoded literal; the prompt's
// user-fillable arguments are auto-derived from the resolved prompt, not declared
// as inputs. The single primitive below resolves a prompt id to its declared
// arguments and the classification rules turn each `send`'s bindings into form
// fields + a compatibility verdict. Reused by the form descriptor and invoke
// pre-flight; the same pass also captures the exact MCP argument map execution
// receives after compatibility validation succeeds.

/// Build an invocation-rejected [`WorkflowError`]. The crate's own `invocation`
/// constructor is `pub(crate)`, so we construct the public variant directly —
/// these app-layer rejections map to `AppError::Workflow` like the crate's own.
fn invocation_msg(message: String) -> WorkflowError {
    WorkflowError::Invocation { message }
}

/// One hardcoded prompt's schema-resolution outcome.
enum PromptSchema {
    /// Resolved to its declared arguments (possibly empty).
    Resolved {
        id: PromptId,
        arguments: Vec<PromptArgument>,
    },
    /// A `builtin`/`local` id that doesn't resolve — **definitively missing**. These
    /// providers resolve directly (compiled-in / filesystem scan), so a miss can
    /// never become present via a sync (e.g. a `local:ghost` typo). A blocking
    /// error, surfaced immediately — *not* `Unresolved`, which would spin forever.
    Missing,
    /// An **MCP** id absent from the cache — possibly just a cold/stale cache
    /// pending a sync, so not a hard error. The form treats this as pending and
    /// re-checks after a sync; only still-missing-after-a-settled-sync is an error.
    Unresolved,
    /// The literal isn't a `provider:name` id — a malformed workflow definition.
    Malformed,
}

/// Resolve a hardcoded prompt id to its declared arguments via the prompt cache.
/// Provider-aware on a miss: `builtin`/`local` resolve directly (so a miss is
/// definitively `Missing`), while an MCP miss is `Unresolved` (a sync may still
/// make it appear).
fn resolve_prompt_schema(
    prompts: &PromptService,
    snapshot: &PromptResolutionSnapshot,
    id: &str,
) -> PromptSchema {
    match PromptId::parse(id) {
        Ok(pid) => match if pid.provider == switchboard_prompts::LOCAL_PROVIDER
            || pid.provider == switchboard_prompts::BUILTIN_PROVIDER
        {
            prompts.get(&pid.provider, &pid.name)
        } else {
            snapshot.get(&pid.provider, &pid.name)
        } {
            Some(prompt) => PromptSchema::Resolved {
                id: pid,
                arguments: prompt.arguments,
            },
            None if pid.provider == switchboard_prompts::LOCAL_PROVIDER
                || pid.provider == switchboard_prompts::BUILTIN_PROVIDER =>
            {
                PromptSchema::Missing
            }
            None => PromptSchema::Unresolved,
        },
        Err(_) => PromptSchema::Malformed,
    }
}

/// Every top-level `send` that hardcodes a prompt, as `(prompt_id,
/// template_var_keys)`. A top-level scan is complete for an invocable workflow: a
/// prompt send nested in a `for_each` is unreachable without that `for_each`,
/// which gates the workflow non-invocable (mirrors `Workflow::gated_step_kind`).
fn hardcoded_prompt_sends(workflow: &Workflow) -> Vec<(&str, Vec<&str>)> {
    workflow
        .steps
        .iter()
        .filter_map(|labeled| match &labeled.step {
            Step::Send(send) => send.prompt.as_deref().map(|id| {
                let keys = send.template_vars.iter().map(|(k, _)| k.as_str()).collect();
                (id, keys)
            }),
            _ => None,
        })
        .collect()
}

/// A user-fillable prompt argument surfaced in the form — the `A \ T` set (a
/// declared prompt argument with no `template_vars` binding), merged across
/// prompts by name.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DerivedArgInfo {
    pub name: String,
    pub required: bool,
    pub description: Option<String>,
    /// The hardcoded prompt id(s) this field feeds — a light "which prompt" label;
    /// more than one when two prompts share a same-named argument.
    pub prompts: Vec<String>,
}

/// A binding/collision problem that blocks invocation.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct BindingIssue {
    /// The prompt id(s) involved; empty `argument` means the whole id is the
    /// problem (malformed).
    pub prompt: String,
    pub argument: String,
    pub reason: String,
}

/// Why a prompt remained unavailable after its provider cache settled.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AvailabilityIssue {
    pub prompt: String,
    pub provider: String,
    pub kind: AvailabilityIssueKind,
    /// Provider-supplied diagnostic detail, redacted by the prompt service.
    pub message: Option<String>,
}

/// Machine-readable recovery category for an unavailable workflow prompt.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AvailabilityIssueKind {
    NeedsAuth,
    NotConfigured,
    MissingPrompt,
    StoreUnavailable,
    ProviderError,
    Unknown,
}

/// Whether a workflow's hardcoded prompts are runnable as picked.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum FormCompatibility {
    /// Every prompt resolved and every binding is valid.
    Ok,
    /// A prompt drifted: an invalid binding (`template_vars` targets a missing
    /// argument), a malformed id, or a disallowed collision. Blocks Run.
    Incompatible { issues: Vec<BindingIssue> },
    /// One or more MCP prompts are absent from the current cache. This is an
    /// internal pre-sync classification; the fresh IPC path always settles it.
    Unresolved { prompts: Vec<String> },
    /// A prompt stayed unresolved after an on-demand sync settled. The issues
    /// distinguish provider connectivity/auth/store failures from a successful
    /// listing that simply did not contain the named prompt.
    Unavailable { issues: Vec<AvailabilityIssue> },
}

/// The complete invocation form for a picked workflow: declared inputs plus the
/// auto-derived user-fillable prompt-argument fields, plus a compatibility
/// verdict. Resolved per-pick (not in `list`), so a cold prompt cache costs one
/// workflow's resolution, not every workflow's on every menu render.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WorkflowFormDescriptor {
    pub name: String,
    pub description: Option<String>,
    pub is_builtin: bool,
    pub invocable: bool,
    pub inputs: Vec<WorkflowInputInfo>,
    pub derived_args: Vec<DerivedArgInfo>,
    pub compatibility: FormCompatibility,
    /// The workflow's steps with **declared** recipients (slots unresolved), for
    /// the composer preview — the frontend resolves slots live against the form's
    /// bindings as the user assigns agents.
    pub steps: Vec<WorkflowStepInfo>,
}

/// The resolved form: the user-fillable derived fields, the compatibility
/// verdict, and the declared `text` inputs whose shadowed prompt argument is
/// **required**. The last is load-bearing for soundness: a `text?` input may
/// shadow a required prompt arg, and without enforcing it non-blank the workflow
/// would pass pre-flight and then fail at prompt render (the renderer rejects a
/// missing required arg). Both the descriptor and invoke use these together.
struct ResolvedForm {
    derived_args: Vec<DerivedArgInfo>,
    compatibility: FormCompatibility,
    /// Exact MCP schema subset accepted by this classification. Invocation
    /// passes it to execution only after compatibility validation succeeds.
    mcp_prompt_arg_names: BTreeMap<(String, String), Vec<String>>,
    /// Names of declared text inputs that feed a required prompt argument — must
    /// be enforced non-blank even when the input was declared optional.
    required_shadows: Vec<String>,
}

/// Merge one user-fillable arg into the by-name namespace: required if *either*
/// prompt requires it; first non-empty description wins; record every prompt it
/// feeds.
fn merge_derived(
    derived: &mut BTreeMap<String, DerivedArgInfo>,
    prompt_id: &str,
    arg: &PromptArgument,
) {
    derived
        .entry(arg.name.clone())
        .and_modify(|existing| {
            existing.required |= arg.required;
            if existing.description.is_none() {
                existing.description.clone_from(&arg.description);
            }
            if !existing.prompts.iter().any(|p| p == prompt_id) {
                existing.prompts.push(prompt_id.to_owned());
                // Symmetric to the text-shadow log in `classify_form`: a share is
                // surfaced (here a dev-log, plus `DerivedArgInfo.prompts` in the
                // descriptor) so it's diagnosable rather than silent.
                tracing::debug!(
                    arg = %arg.name,
                    prompt = prompt_id,
                    "workflow form: prompt argument shared across multiple prompts"
                );
            }
        })
        .or_insert_with(|| DerivedArgInfo {
            name: arg.name.clone(),
            required: arg.required,
            description: arg.description.clone(),
            prompts: vec![prompt_id.to_owned()],
        });
}

/// Classify every hardcoded prompt's bindings into the form's derived fields plus
/// a compatibility verdict, applying the merge-by-name + type-aware-collision
/// rules. Shared by the descriptor command and invoke pre-flight so they never
/// disagree. Binding classification per `send` (prompt args `A`, `template_vars`
/// keys `T`): computed `A ∩ T` is hidden; invalid `T \ A` blocks; user-fillable
/// `A \ T` becomes a field. Collisions with a declared input: a `text` input
/// shadows-and-satisfies (one field, its value also feeds the prompt); a non-text
/// input is the *only* collision that is an error.
fn classify_form(
    workflow: &Workflow,
    prompts: &PromptService,
    snapshot: &PromptResolutionSnapshot,
) -> ResolvedForm {
    let declared: BTreeMap<&str, InputType> = workflow
        .inputs
        .iter()
        .map(|i| (i.name.as_str(), i.ty))
        .collect();

    let mut derived: BTreeMap<String, DerivedArgInfo> = BTreeMap::new();
    let mut issues: Vec<BindingIssue> = Vec::new();
    let mut unresolved: Vec<String> = Vec::new();
    let mut mcp_prompt_arg_names: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();

    for (id, tvar_keys) in hardcoded_prompt_sends(workflow) {
        match resolve_prompt_schema(prompts, snapshot, id) {
            PromptSchema::Malformed => issues.push(BindingIssue {
                prompt: id.to_owned(),
                argument: String::new(),
                reason: format!("`{id}` is not a valid prompt id"),
            }),
            // Definitively missing (local/builtin): a blocking error shown at once,
            // not a pending "resolving" state — no sync will make it appear.
            PromptSchema::Missing => issues.push(BindingIssue {
                prompt: id.to_owned(),
                argument: String::new(),
                reason: format!("prompt `{id}` not found"),
            }),
            PromptSchema::Unresolved => unresolved.push(id.to_owned()),
            PromptSchema::Resolved {
                id: prompt_id,
                arguments: args,
            } => {
                if prompt_id.provider != switchboard_prompts::LOCAL_PROVIDER
                    && prompt_id.provider != switchboard_prompts::BUILTIN_PROVIDER
                {
                    mcp_prompt_arg_names.insert(
                        (prompt_id.provider, prompt_id.name),
                        args.iter().map(|argument| argument.name.clone()).collect(),
                    );
                }
                let arg_names: HashSet<&str> = args.iter().map(|a| a.name.as_str()).collect();
                // Invalid bindings: T \ A — a template_vars key the prompt has no
                // argument for. Any one is a blocking incompatibility (drift).
                for key in &tvar_keys {
                    if !arg_names.contains(key) {
                        issues.push(BindingIssue {
                            prompt: id.to_owned(),
                            argument: (*key).to_owned(),
                            reason: format!(
                                "prompt `{id}` has no argument `{key}` (the workflow binds it via template_vars)"
                            ),
                        });
                    }
                }
                // User-fillable: A \ T (skip computed A ∩ T), merged by name.
                for arg in &args {
                    if tvar_keys.contains(&arg.name.as_str()) {
                        continue;
                    }
                    merge_derived(&mut derived, id, arg);
                }
            }
        }
    }

    // Type-aware collisions with declared inputs.
    let mut surviving = Vec::new();
    let mut required_shadows = Vec::new();
    for (name, info) in derived {
        match declared.get(name.as_str()) {
            // text/text? input shadows-and-satisfies: the declared input is the
            // one field and its value also feeds the prompt; drop the duplicate.
            // If the shadowed prompt arg is required, the declared input must be
            // enforced non-blank (even if declared `text?`) so pre-flight stays
            // sound — otherwise the run would start and fail at prompt render.
            Some(InputType::Text) => {
                if info.required {
                    required_shadows.push(name.clone());
                }
                tracing::debug!(
                    arg = %name,
                    required = info.required,
                    "workflow form: text input feeds the prompt argument of the same name"
                );
            }
            // A non-text input feeding a string prompt arg is the only error case.
            Some(InputType::Agent | InputType::AgentList | InputType::TextList) => {
                issues.push(BindingIssue {
                    prompt: info.prompts.join(", "),
                    argument: name.clone(),
                    reason: format!(
                        "declared input `{name}` collides with a string prompt argument of the same name"
                    ),
                });
            }
            None => surviving.push(info),
        }
    }

    let compatibility = if !issues.is_empty() {
        FormCompatibility::Incompatible { issues }
    } else if unresolved.is_empty() {
        FormCompatibility::Ok
    } else {
        unresolved.sort();
        unresolved.dedup();
        FormCompatibility::Unresolved {
            prompts: unresolved,
        }
    };
    ResolvedForm {
        derived_args: surviving,
        compatibility,
        mcp_prompt_arg_names,
        required_shadows,
    }
}

/// Enforce that every declared input shadowing a required prompt argument has a
/// non-blank bound value (defaults applied). Without this a `text?` shadowing a
/// required arg would pass pre-flight and fail at render. Run after
/// `bind_invocation` so an input's explicit non-blank `default` satisfies it.
fn enforce_required_shadows(
    required_shadows: &[String],
    bound: &BTreeMap<String, ScopeValue>,
) -> Result<(), AppError> {
    for name in required_shadows {
        let filled = matches!(bound.get(name), Some(ScopeValue::Text(s)) if !s.trim().is_empty());
        if !filled {
            return Err(invocation_msg(format!(
                "input {name:?} feeds a required prompt argument and must not be left blank"
            ))
            .into());
        }
    }
    Ok(())
}

/// Split a flat invocation payload into declared-input values and derived
/// prompt-arg values. The two are validated by different paths and conflating
/// them is a correctness regression: `validate_invocation` rejects any key it
/// doesn't declare (so a derived `context` routed through it would be refused),
/// and the derived path must not bypass the required/roster/`[agent]` checks the
/// declared path owns.
fn partition_payload(
    workflow: &Workflow,
    supplied: &BTreeMap<String, InputValue>,
) -> (BTreeMap<String, InputValue>, BTreeMap<String, InputValue>) {
    let declared: HashSet<&str> = workflow.inputs.iter().map(|i| i.name.as_str()).collect();
    let mut declared_vals = BTreeMap::new();
    let mut derived_vals = BTreeMap::new();
    for (k, v) in supplied {
        if declared.contains(k.as_str()) {
            declared_vals.insert(k.clone(), v.clone());
        } else {
            derived_vals.insert(k.clone(), v.clone());
        }
    }
    (declared_vals, derived_vals)
}

/// Validate the derived prompt-arg side of an invocation against the resolved
/// form, returning the derived values as plain strings (the runtime arg map).
/// Blocks an incompatible or not-yet-resolved workflow, rejects an unknown derived
/// key, and enforces required derived args.
fn validate_derived_args(
    derived_args: &[DerivedArgInfo],
    compatibility: &FormCompatibility,
    supplied: &BTreeMap<String, InputValue>,
) -> Result<BTreeMap<String, String>, AppError> {
    match compatibility {
        FormCompatibility::Incompatible { issues } => {
            let detail = issues
                .iter()
                .map(|i| i.reason.clone())
                .collect::<Vec<_>>()
                .join("; ");
            return Err(invocation_msg(format!("workflow cannot run: {detail}")).into());
        }
        FormCompatibility::Unresolved { prompts } => {
            return Err(invocation_msg(format!(
                "workflow prompt(s) not yet available: {} — try again after prompts sync",
                prompts.join(", ")
            ))
            .into());
        }
        FormCompatibility::Unavailable { issues } => {
            let detail = issues
                .iter()
                .map(availability_issue_message)
                .collect::<Vec<_>>()
                .join("; ");
            return Err(invocation_msg(format!("workflow prompt(s) unavailable: {detail}")).into());
        }
        FormCompatibility::Ok => {}
    }

    let known: HashSet<&str> = derived_args.iter().map(|d| d.name.as_str()).collect();
    let mut values = BTreeMap::new();
    for (k, v) in supplied {
        if !known.contains(k.as_str()) {
            return Err(invocation_msg(format!(
                "supplied prompt argument {k:?} is not a fillable argument of this workflow's prompts"
            ))
            .into());
        }
        match v {
            InputValue::Text(s) => values.insert(k.clone(), s.clone()),
            InputValue::List(_) => {
                return Err(invocation_msg(format!(
                    "prompt argument {k:?} must be a single value, not a list"
                ))
                .into());
            }
        };
    }
    for arg in derived_args {
        if arg.required && values.get(&arg.name).is_none_or(|s| s.trim().is_empty()) {
            return Err(invocation_msg(format!(
                "required prompt argument {:?} was not provided",
                arg.name
            ))
            .into());
        }
    }
    Ok(values)
}

/// Resolve a workflow's invocation form: declared inputs + auto-derived
/// user-fillable prompt-argument fields + a compatibility verdict. Resolves the
/// hardcoded prompts on demand (not in `list`); needs no `project_id` because
/// prompts are user-global. This cache-only primitive may report `Unresolved`;
/// the fresh IPC path below owns the sync boundary and returns a terminal result.
#[cfg(test)]
pub fn describe_workflow_form_impl(
    state: &AppState,
    name: &str,
    is_builtin: bool,
) -> Result<WorkflowFormDescriptor, AppError> {
    let snapshot = state.prompts.resolution_snapshot();
    describe_workflow_form_with_snapshot(state, name, is_builtin, &snapshot)
}

fn describe_workflow_form_with_snapshot(
    state: &AppState,
    name: &str,
    is_builtin: bool,
    snapshot: &PromptResolutionSnapshot,
) -> Result<WorkflowFormDescriptor, AppError> {
    let workflow = snapshot_workflow(state, name, is_builtin)?;
    let invocable = workflow.gated_step_kind().is_none();
    let form = classify_form(&workflow, &state.prompts, snapshot);
    // A declared input that feeds a *required* prompt arg is effectively required,
    // even if declared `text?` — report it as required so the form demands it.
    let mut inputs = input_infos(&workflow);
    for info in &mut inputs {
        if form.required_shadows.contains(&info.name) {
            info.optional = false;
        }
    }
    Ok(WorkflowFormDescriptor {
        name: workflow.name.clone(),
        description: Some(workflow.description.clone()),
        is_builtin,
        invocable,
        inputs,
        derived_args: form.derived_args,
        compatibility: form.compatibility,
        steps: step_display(&workflow),
    })
}

/// Resolve a picked workflow form against a settled prompt cache. A cache miss
/// is the only case that touches the network: capture the cache generation,
/// classify once, then conditionally sync. The prompt service's lock-and-recheck
/// coalesces this with startup sync when it is still running; if startup already
/// settled without the prompt, this selection performs the retry itself.
///
/// The returned descriptor is authoritative and does not depend on the lossy
/// global sync event reaching this caller. A request-owned rebuild still notifies
/// other cache consumers; workflow listeners use the cache-only path below, so
/// that event cannot start another network request.
pub async fn describe_workflow_form_fresh_impl(
    state: &AppState,
    name: &str,
    is_builtin: bool,
) -> Result<WorkflowFormDescriptor, AppError> {
    let observed = state.prompts.resolution_snapshot();
    let initial = describe_workflow_form_with_snapshot(state, name, is_builtin, &observed)?;
    if !matches!(initial.compatibility, FormCompatibility::Unresolved { .. }) {
        return Ok(initial);
    }

    crate::commands::sync_prompts_if_generation_and_notify(
        state.prompts.clone(),
        Arc::clone(&state.emitter),
        observed.generation(),
    )
    .await;
    describe_workflow_form_cache_only_impl(state, name, is_builtin)
}

/// Reclassify a workflow against the currently published prompt cache and
/// provider-status snapshot. This path is used after an independent sync event
/// and is structurally incapable of starting network or credential work.
pub fn describe_workflow_form_cache_only_impl(
    state: &AppState,
    name: &str,
    is_builtin: bool,
) -> Result<WorkflowFormDescriptor, AppError> {
    let snapshot = state.prompts.resolution_snapshot();
    let mut descriptor = describe_workflow_form_with_snapshot(state, name, is_builtin, &snapshot)?;
    settle_unresolved_compatibility(&mut descriptor, &snapshot);
    Ok(descriptor)
}

/// Turn a post-sync cache miss into an actionable terminal state. Before the
/// sync, absence is ambiguous and remains `Unresolved`; afterwards the provider
/// status tells us whether the user has a connection/auth/store problem or the
/// successfully-listed provider simply lacks that prompt.
fn settle_unresolved_compatibility(
    descriptor: &mut WorkflowFormDescriptor,
    snapshot: &PromptResolutionSnapshot,
) {
    let FormCompatibility::Unresolved {
        prompts: unresolved,
    } = &descriptor.compatibility
    else {
        return;
    };
    let issues = unresolved
        .iter()
        .map(|id| {
            let provider = PromptId::parse(id)
                .map(|parsed| parsed.provider)
                .unwrap_or_default();
            let (kind, message) = match snapshot.provider_status(&provider) {
                Some(ProviderStatus::Ok { .. }) => (AvailabilityIssueKind::MissingPrompt, None),
                Some(ProviderStatus::Errored { message }) => {
                    (AvailabilityIssueKind::ProviderError, Some(message.clone()))
                }
                Some(ProviderStatus::StoreUnavailable) => {
                    (AvailabilityIssueKind::StoreUnavailable, None)
                }
                Some(ProviderStatus::NeedsAuth) => (AvailabilityIssueKind::NeedsAuth, None),
                None if !snapshot.is_provider_configured(&provider)
                    && (snapshot.was_provider_removed(&provider)
                        || snapshot.configuration_complete()) =>
                {
                    (AvailabilityIssueKind::NotConfigured, None)
                }
                Some(ProviderStatus::Unknown) | None => (AvailabilityIssueKind::Unknown, None),
            };
            AvailabilityIssue {
                prompt: id.clone(),
                provider,
                kind,
                message,
            }
        })
        .collect();
    descriptor.compatibility = FormCompatibility::Unavailable { issues };
}

fn availability_issue_message(issue: &AvailabilityIssue) -> String {
    let AvailabilityIssue {
        prompt,
        provider,
        kind,
        message,
    } = issue;
    match kind {
        AvailabilityIssueKind::NeedsAuth => {
            format!("provider `{provider}` needs sign-in before prompt `{prompt}` can be used")
        }
        AvailabilityIssueKind::NotConfigured => {
            format!(
                "prompt `{prompt}` is unavailable because provider `{provider}` is not configured"
            )
        }
        AvailabilityIssueKind::MissingPrompt => {
            format!("prompt `{prompt}` was not returned by provider `{provider}`")
        }
        AvailabilityIssueKind::StoreUnavailable => format!(
            "provider `{provider}` could not resolve prompt `{prompt}` because the credential store is unavailable"
        ),
        AvailabilityIssueKind::ProviderError => format!(
            "provider `{provider}` failed to sync prompt `{prompt}`: {}",
            message.as_deref().unwrap_or("unknown provider error")
        ),
        AvailabilityIssueKind::Unknown => {
            format!("provider `{provider}` did not finish resolving prompt `{prompt}`")
        }
    }
}

/// Validate a workflow invocation: capability gate + partitioned invocation rules
/// (declared inputs via `validate_invocation`; derived prompt args via the
/// classification + required-fill check, re-resolved here so invoke is authoritative).
pub fn validate_workflow_invocation_impl(
    state: &AppState,
    project_id: ProjectId,
    name: &str,
    is_builtin: bool,
    inputs: &BTreeMap<String, InputValue>,
) -> Result<(), AppError> {
    let workflow = snapshot_workflow(state, name, is_builtin)?;
    if workflow.gated_step_kind().is_some() {
        return Err(AppError::WorkflowStepUnsupported);
    }
    let roster = roster_for_project(state, project_id);
    let names: Vec<String> = roster.iter().map(|r| r.name.clone()).collect();

    let (declared, derived) = partition_payload(&workflow, inputs);
    // Bind (not just validate) the declared inputs so defaults are applied before
    // the required-shadow check sees them.
    let bound = bind_invocation(&workflow, &declared, &names)?;
    let snapshot = state.prompts.resolution_snapshot();
    let form = classify_form(&workflow, &state.prompts, &snapshot);
    validate_derived_args(&form.derived_args, &form.compatibility, &derived)?;
    enforce_required_shadows(&form.required_shadows, &bound)?;
    Ok(())
}

// --- invoke ------------------------------------------------------------------

/// Register a live run before its task is spawned, so cancel/list see it
/// immediately.
///
/// Enforces one run per project **atomically** under the registry lock: the
/// existing-run check and the insert happen under one acquisition, so two
/// concurrent invokes cannot both pass. Refuses, under the same acquisition, a
/// project where an agent is being removed over agent access, or where an
/// agent was deleted since the run read its roster (`deletions_seen`), so a
/// run never starts bound to an agent that is going or gone (see
/// [`AppState::agent_removals`]). Refuses, under the same acquisition, while
/// work intake is closed, so an update's check of this map either sees the
/// run or the run is refused.
fn register_live_run(
    state: &AppState,
    project_id: ProjectId,
    deletions_seen: u64,
    run_id: uuid::Uuid,
    run: ActiveRun,
) -> Result<(), AppError> {
    let mut runs = lock(&state.workflow_runs);
    if let Some(closed) = state.intake.closed() {
        return Err(AppError::WorkIntakeClosed(closed));
    }
    if runs.values().any(|r| r.project_id == project_id) {
        return Err(AppError::WorkflowAlreadyRunning { project_id });
    }
    {
        let removals = lock(&state.agent_removals);
        if removals.in_progress.contains_key(&project_id)
            || removals.deletions(project_id) != deletions_seen
        {
            return Err(AppError::WorkflowBlockedByAgentRemoval { project_id });
        }
    }
    runs.insert(run_id, run);
    Ok(())
}

/// Validate, bind, snapshot, and launch a workflow run on a background task,
/// returning its `run_id` immediately. The interpreter dispatches every step
/// backend-side; there is no per-step frontend round-trip.
#[cfg(test)]
pub fn invoke_workflow_impl(
    state: &AppState,
    project_id: ProjectId,
    name: &str,
    is_builtin: bool,
    inputs: &BTreeMap<String, InputValue>,
    home_dir: &Path,
) -> Result<Uuid, AppError> {
    invoke_workflow_with(
        state,
        project_id,
        name,
        is_builtin,
        inputs,
        home_dir,
        &InvokeOptions::default(),
    )
}

/// Admission and preparation details supplied by the invoking surface.
#[derive(Default)]
pub struct InvokeOptions {
    pub archive_revision: Option<u64>,
    /// Agent-typed inputs carry agent **ids** rather than names. They are
    /// converted to names against the very roster the run binds with — never
    /// an earlier read — so a rename and name reuse between two reads cannot
    /// run the wrong agent.
    pub agent_inputs_are_ids: bool,
    /// The agents the window reported it is listening to. A run whose steps
    /// resolve to any other agent is refused rather than running invisibly,
    /// the same rule a send applies per recipient. Checked against the roster
    /// this run binds with, which can be newer than the window's.
    pub hearing: crate::ops::desktop_sync::Hearing,
    /// Started through the agent tools: recorded on the live run, which an
    /// orchestrator may then cancel.
    pub through_agent_access: bool,
}

/// [`invoke_workflow_impl`] with [`InvokeOptions`].
pub fn invoke_workflow_with(
    state: &AppState,
    project_id: ProjectId,
    name: &str,
    is_builtin: bool,
    inputs: &BTreeMap<String, InputValue>,
    home_dir: &Path,
    options: &InvokeOptions,
) -> Result<Uuid, AppError> {
    let admission = crate::admission::reserve(state, project_id, options.archive_revision)?;
    invoke_admitted_workflow(
        state, &admission, name, is_builtin, inputs, home_dir, options,
    )
}

pub(crate) fn invoke_admitted_workflow(
    state: &AppState,
    admission: &crate::admission::Reservation<'_>,
    name: &str,
    is_builtin: bool,
    inputs: &BTreeMap<String, InputValue>,
    home_dir: &Path,
    options: &InvokeOptions,
) -> Result<Uuid, AppError> {
    let project_id = admission.project_id();
    let workflow = snapshot_workflow(state, name, is_builtin)?;
    if workflow.gated_step_kind().is_some() {
        return Err(AppError::WorkflowStepUnsupported);
    }

    let (project, generation, roster, deletions) = capture_run_snapshot(state, project_id)?;
    let names: Vec<String> = roster.iter().map(|r| r.name.clone()).collect();
    let converted;
    let inputs = if options.agent_inputs_are_ids {
        converted = agent_ids_to_names(&workflow, inputs, &roster, project_id)?;
        &converted
    } else {
        inputs
    };

    // Partition the flat payload: declared inputs go through `validate_invocation`
    // + `bind_invocation`; derived prompt args through the classification +
    // required-fill check. Invoke is authoritative — it re-resolves the prompt
    // schemas here (a prompt can change between form-open and invoke).
    let (declared, derived) = partition_payload(&workflow, inputs);
    let bound = bind_invocation(&workflow, &declared, &names)?;
    let snapshot = state.prompts.resolution_snapshot();
    let form = classify_form(&workflow, &state.prompts, &snapshot);
    let derived_values = validate_derived_args(&form.derived_args, &form.compatibility, &derived)?;
    enforce_required_shadows(&form.required_shadows, &bound)?;

    // The run's user-fillable prompt-arg values: the derived args, plus every
    // declared `text` input (the shadow-and-satisfy escape hatch — a text input
    // may feed a prompt argument of the same name). Kept separate from the
    // workflow template scope so a prompt arg can't shadow a `text:` template var.
    let mut user_args: BTreeMap<String, String> = bound
        .iter()
        .filter_map(|(k, v)| match v {
            ScopeValue::Text(s) => Some((k.clone(), s.clone())),
            ScopeValue::List(_) => None,
        })
        .collect();
    user_args.extend(derived_values);

    let agents: BTreeMap<String, AgentId> = roster
        .iter()
        .map(|r| (canonicalize_for_uniqueness(&r.name), r.id))
        .collect();
    let unheard = options.hearing.unheard(roster.iter().map(|r| r.id));

    let provider = Arc::new(
        ProjectDispatchFactoryProvider::new(state, &project, &roster, home_dir, generation)
            .with_unheard(unheard.clone())
            .with_agent_access(options.through_agent_access),
    );

    let run_id = Uuid::now_v7();
    let run_path = project.run_path(run_id);
    prepare_run_dir(&project)?;
    let workflow_name = workflow.name.clone();
    let cancel = CancellationToken::new();
    let done = Arc::new(tokio::sync::Notify::new());

    // Live-view step snapshot with recipients resolved to the bound agent names.
    let resolved_steps = resolve_step_display(&step_display(&workflow), &bound);
    refuse_unheard_recipients(&resolved_steps, &roster, &unheard)?;

    let sink = Arc::new(ChannelProgressSink::new(
        run_id,
        project_id,
        workflow_name.clone(),
        workflow.steps.len(),
        Arc::clone(&state.emitter),
        Arc::clone(&state.workflow_runs),
    ));

    // A held failed/interrupted run occupies the project too: it replaces the
    // compose box until dismissed, so launching requires dismissing it first.
    if project_has_held_run(state, &project, project_id) {
        return Err(AppError::WorkflowRunRequiresDismissal { project_id });
    }

    // `project` was captured well above; a lifecycle operation can complete in
    // between (see `reject_if_generation_changed`).
    crate::commands::reject_if_generation_changed(state, project_id, generation)?;
    register_live_run(
        state,
        project_id,
        deletions,
        run_id,
        ActiveRun {
            cancel: cancel.clone(),
            project_id,
            workflow: workflow_name.clone(),
            snapshot: RunSnapshot {
                total_steps: workflow.steps.len(),
                current_step: 0,
            },
            steps: resolved_steps,
            resolved: BTreeMap::new(),
            through_agent_access: options.through_agent_access,
            done: Arc::clone(&done),
        },
    )?;

    let run = WorkflowRun {
        mcp_prompt_arg_names: form.mcp_prompt_arg_names,
        workflow,
        inputs: bound,
        user_args,
        agents,
        dispatcher: Arc::clone(&state.dispatcher),
        prompts: state.prompts.clone(),
        factories: provider,
        run_path: run_path.clone(),
        progress: sink,
        cancel,
    };

    // Held for the run's whole life, so the machine can't sleep while a step
    // prepares its next turn (an MCP prompt render, the harness launch) — gaps no
    // turn covers. Taken here rather than inside the task so an accepted run is
    // held from the moment it's registered; moved in so a panicking run still
    // drops it. See `WakeLock::lease` before adding a step that waits on the user.
    let awake = state.wake_lock.lease();
    let workflow_runs = Arc::clone(&state.workflow_runs);
    tokio::spawn(async move {
        let status = run.execute().await;
        // Released before the registry entry goes, so a run that has left the
        // registry is never still holding the machine awake.
        drop(awake);
        // The run is terminal: drop the registry entry, apply retention, then
        // signal completion (`notify_one` so a teardown waiter that hasn't parked
        // yet still gets the wakeup).
        //
        // **The user notification is deliberately not fired here.** A run's
        // terminal is reported by the frontend's completion tracker at the
        // project-idle boundary instead, so a run finishing while manual sends are
        // still in flight produces one notification for the whole project rather
        // than one for the run and another for the sends. The progress event this
        // task's sink already emitted carries the status the tracker needs.
        lock(&workflow_runs).remove(&run_id);
        apply_retention(&run_path, status);
        done.notify_one();
    });

    Ok(run_id)
}

/// Refuse a run whose steps resolve to an agent the window cannot listen to —
/// slots and literal names alike, since a step may name an agent directly.
fn refuse_unheard_recipients(
    resolved_steps: &[WorkflowStepInfo],
    roster: &[AgentRecord],
    unsubscribed: &[AgentId],
) -> Result<(), AppError> {
    if unsubscribed.is_empty() {
        return Ok(());
    }
    let unheard = resolved_steps
        .iter()
        .flat_map(|step| step.recipients.iter())
        .filter_map(|r| match r {
            RecipientRef::Literal { name } => roster
                .iter()
                .find(|a| canonicalize_for_uniqueness(&a.name) == canonicalize_for_uniqueness(name))
                .map(|a| a.id),
            RecipientRef::Slot { .. } => None,
        })
        .find(|id| unsubscribed.contains(id));
    match unheard {
        Some(agent_id) => Err(AppError::DesktopUnavailable { agent_id }),
        None => Ok(()),
    }
}

/// Convert the agent-typed inputs from ids to the names the workflow engine
/// validates against, using the roster the invocation captured.
fn agent_ids_to_names(
    workflow: &Workflow,
    inputs: &BTreeMap<String, InputValue>,
    roster: &[AgentRecord],
    project_id: ProjectId,
) -> Result<BTreeMap<String, InputValue>, AppError> {
    let to_name = |id: &str| -> Result<String, AppError> {
        let agent_id: AgentId = id.parse().map_err(|e| AppError::invalid_uuid(id, e))?;
        roster
            .iter()
            .find(|a| a.id == agent_id)
            .map(|a| a.name.clone())
            .ok_or(AppError::UnknownRecipient {
                project_id,
                agent_id,
            })
    };
    let mut converted = inputs.clone();
    for decl in workflow.inputs.iter().filter(|d| d.ty.is_agent()) {
        let Some(value) = converted.get_mut(&decl.name) else {
            continue;
        };
        *value = match value {
            InputValue::Text(id) => InputValue::Text(to_name(id)?),
            InputValue::List(ids) => {
                InputValue::List(ids.iter().map(|id| to_name(id)).collect::<Result<_, _>>()?)
            }
        };
    }
    Ok(converted)
}

/// Retention keyed off the returned status: prune a `Complete`/`Cancelled` run
/// file; retain a `Failed` file (surfaced until abandon). `Interrupted` is never
/// produced here (it exists only because the process died).
fn apply_retention(run_path: &Path, status: RunStatus) {
    if !matches!(status, RunStatus::Complete | RunStatus::Cancelled) {
        return;
    }
    match std::fs::remove_file(run_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!(path = %run_path.display(), error = %e, "could not prune workflow run file");
        }
    }
}

// --- cancel ------------------------------------------------------------------

/// Fire the run's cancel token; the interpreter observes it and finishes
/// `cancelled`. No-op if the run already finished (a stale cancel is harmless).
pub fn cancel_workflow_run_impl(state: &AppState, run_id: Uuid) {
    let token = lock(&state.workflow_runs)
        .get(&run_id)
        .map(|run| run.cancel.clone());
    if let Some(token) = token {
        token.cancel();
    }
}

// --- list runs ---------------------------------------------------------------

/// All runs the indicator should show for a project: live runs (from the
/// registry), retained **failed** runs, and **interrupted** runs (a run file with
/// no terminal record, not in the live registry). Complete/cancelled files were
/// pruned on terminal and do not appear.
/// Whether the project has a retained **failed/interrupted** run awaiting
/// dismissal — which occupies the project the same way a live run does. Scanned
/// **outside** the registry lock by the caller (the lock is only taken briefly to
/// read live ids): `read_run_files` does blocking I/O and `workflow_runs` is a
/// sync mutex. Live runs are excluded because their not-yet-terminal file would
/// otherwise classify as `interrupted`.
/// Create a project's run-record directory before launching a run. `append_jsonl`
/// creates the file but not its parent, so without this every record write fails
/// (silently, to a warning) and a failed/interrupted run never survives a restart.
/// Fail loudly here rather than start a run whose records can't persist.
fn prepare_run_dir(project: &Project) -> Result<(), AppError> {
    let runs_dir = project.runs_dir();
    std::fs::create_dir_all(&runs_dir).map_err(|source| AppError::WorkflowRunSetupIo {
        path: runs_dir,
        source,
    })
}

fn project_has_held_run(state: &AppState, project: &Project, project_id: ProjectId) -> bool {
    let live_ids: Vec<Uuid> = {
        let runs = lock(&state.workflow_runs);
        runs.iter()
            .filter(|(_, r)| r.project_id == project_id)
            .map(|(id, _)| *id)
            .collect()
    };
    read_run_files(&project.runs_dir())
        .into_iter()
        .any(|(id, records)| {
            !live_ids.contains(&id)
                && classify_run_file(id, &records)
                    .is_some_and(|info| matches!(info.status, "failed" | "interrupted"))
        })
}

pub fn list_workflow_runs_impl(state: &AppState, project_id: ProjectId) -> Vec<WorkflowRunInfo> {
    let mut out = Vec::new();
    let mut live_ids: Vec<Uuid> = Vec::new();
    {
        let runs = lock(&state.workflow_runs);
        for (id, run) in runs.iter() {
            if run.project_id != project_id {
                continue;
            }
            live_ids.push(*id);
            out.push(WorkflowRunInfo {
                run_id: id.to_string(),
                workflow: run.workflow.clone(),
                step: run.snapshot.current_step,
                total: run.snapshot.total_steps,
                status: "running",
                reason: None,
                steps: run.steps.clone(),
            });
        }
    }

    // Scan the project's run files for retained-failed and interrupted runs not
    // already represented by a live registry entry.
    let project = lock(&state.projects).get(&project_id).cloned();
    if let Some(project) = project {
        for (run_id, records) in read_run_files(&project.runs_dir()) {
            if live_ids.contains(&run_id) {
                continue;
            }
            if let Some(info) = classify_run_file(run_id, &records) {
                out.push(info);
            }
        }
    }
    out
}

/// `(run_id, records)` for every parseable `*.jsonl` in `runs_dir`.
pub(crate) fn read_run_files(runs_dir: &Path) -> Vec<(Uuid, Vec<RunRecord>)> {
    let Ok(entries) = std::fs::read_dir(runs_dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|path| {
            let run_id: Uuid = path.file_stem()?.to_string_lossy().parse().ok()?;
            let records = switchboard_core::read_jsonl::<RunRecord>(&path).ok()?;
            Some((run_id, records))
        })
        .collect()
}

/// Classify a run file (not in the live registry) into the run info the indicator
/// shows, or `None` if it is a pruned/complete/cancelled terminal that shouldn't
/// surface.
pub(crate) fn classify_run_file(run_id: Uuid, records: &[RunRecord]) -> Option<WorkflowRunInfo> {
    let mut workflow = String::new();
    let mut total = 0usize;
    let mut completed = 0usize;
    let mut steps: Vec<WorkflowStepInfo> = Vec::new();
    let mut terminal: Option<(TerminalStatus, Option<usize>, Option<String>)> = None;
    for record in records {
        match record {
            RunRecord::Started {
                workflow: name,
                total_steps,
                steps: snapshot,
                ..
            } => {
                workflow.clone_from(name);
                total = *total_steps;
                steps.clone_from(snapshot);
            }
            RunRecord::StepCompleted { .. } => completed += 1,
            RunRecord::Terminal {
                status,
                failed_step,
                reason,
                ..
            } => terminal = Some((*status, *failed_step, reason.clone())),
            _ => {}
        }
    }
    match terminal {
        // A failed terminal is retained and surfaced for abandon.
        Some((TerminalStatus::Failed, failed_step, reason)) => Some(WorkflowRunInfo {
            run_id: run_id.to_string(),
            workflow,
            step: failed_step.unwrap_or(completed),
            total,
            status: "failed",
            reason,
            steps,
        }),
        // Complete/cancelled should already be pruned; never surface it.
        Some(_) => None,
        // No terminal record → the process died mid-run.
        None => Some(WorkflowRunInfo {
            run_id: run_id.to_string(),
            workflow,
            step: completed,
            total,
            status: "interrupted",
            reason: None,
            steps,
        }),
    }
}

// --- abandon -----------------------------------------------------------------

/// Delete a `failed` or `interrupted` run file (the run indicator's Abandon
/// action). Complete/cancelled files were already pruned on terminal. Refuses a
/// **live** run — deleting its file would just be recreated on the interpreter's
/// next record; the run must be cancelled first.
pub fn abandon_workflow_run_impl(
    state: &AppState,
    project_id: ProjectId,
    run_id: Uuid,
) -> Result<(), AppError> {
    if lock(&state.workflow_runs).contains_key(&run_id) {
        return Err(AppError::WorkflowRunActive { run_id });
    }
    let project = lock(&state.projects)
        .get(&project_id)
        .cloned()
        .ok_or(AppError::ProjectNotLoaded(project_id))?;
    let path = project.run_path(run_id);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(AppError::WorkflowRunNotFound { run_id })
        }
        Err(source) => Err(AppError::WorkflowCopyIo { path, source }),
    }
}

// --- copy built-in to my workflows -------------------------------------------

/// Copy a built-in workflow into the directory's `workflows/` folder as
/// `<name>.yaml`, refusing to overwrite an existing file. Thereafter it lists as
/// a normal (non-built-in) directory workflow.
pub fn copy_builtin_workflow_impl(name: &str, workflows_dir: &Path) -> Result<PathBuf, AppError> {
    let content = builtin_workflow_content(name).ok_or_else(|| AppError::WorkflowNotFound {
        name: name.to_owned(),
    })?;
    let dest = workflows_dir.join(format!("{name}.yaml"));
    // Refuse if *either* extension already holds this name — the directory scan
    // and `snapshot_workflow` both treat `.yaml`/`.yml` as the same workflow, so
    // creating `<name>.yaml` next to an existing `<name>.yml` would be a duplicate.
    for ext in ["yaml", "yml"] {
        let existing = workflows_dir.join(format!("{name}.{ext}"));
        if existing.exists() {
            return Err(AppError::WorkflowCopyExists { path: existing });
        }
    }
    std::fs::create_dir_all(workflows_dir).map_err(|source| AppError::WorkflowCopyIo {
        path: workflows_dir.to_path_buf(),
        source,
    })?;
    std::fs::write(&dest, content).map_err(|source| AppError::WorkflowCopyIo {
        path: dest.clone(),
        source,
    })?;
    Ok(dest)
}

/// The user-global workflows folder — where "Copy to my workflows" writes and
/// "Open workflows folder" opens. Errors if no config dir was resolved.
pub fn user_workflows_dir(state: &AppState) -> Result<PathBuf, AppError> {
    workflows_dir(state).map(Path::to_path_buf)
}

// --- teardown ----------------------------------------------------------------

/// Hard ceiling on how long teardown waits for cancelled runs to settle before
/// it proceeds anyway. A wedged run mustn't block an irreversible
/// directory-removal/project-deletion forever; if the deadline elapses we proceed
/// **with a warning** so the stuck run is diagnosable (the alternative — a silent
/// fall-through — is what hides a later misclassified run).
const RUN_TEARDOWN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// Cancel all live runs for the given projects and await them reaching terminal,
/// **before** the caller drains agents. Collects each run's cancel token **and
/// its completion signal** under the registry lock (so the owning task removing
/// its own entry can't strand the waiter), releases the lock, fires the cancels,
/// then awaits the signals under one bounded deadline. Awaiting terminal here is
/// what makes each run resolve `cancelled` (not `failed`) and stops it dispatching
/// against state about to be unloaded; on deadline we warn and proceed.
pub async fn cancel_runs_for_projects(state: &AppState, project_ids: &[ProjectId]) {
    let handles: Vec<(Uuid, CancellationToken, Arc<tokio::sync::Notify>)> = {
        let runs = lock(&state.workflow_runs);
        runs.iter()
            .filter(|(_, run)| project_ids.contains(&run.project_id))
            .map(|(id, run)| (*id, run.cancel.clone(), Arc::clone(&run.done)))
            .collect()
    };
    if handles.is_empty() {
        return;
    }
    for (_, token, _) in &handles {
        token.cancel();
    }
    // Await every run's completion signal concurrently under one deadline. The
    // tasks fire `notify_one` after removing their registry entries, so by the
    // time a wait resolves the entry is gone and the run file pruned/retained.
    let waits = handles
        .iter()
        .map(|(_, _, done)| done.notified())
        .collect::<Vec<_>>();
    if tokio::time::timeout(RUN_TEARDOWN_DEADLINE, futures::future::join_all(waits))
        .await
        .is_err()
    {
        let stuck: Vec<Uuid> = {
            let runs = lock(&state.workflow_runs);
            handles
                .iter()
                .filter(|(id, _, _)| runs.contains_key(id))
                .map(|(id, _, _)| *id)
                .collect()
        };
        tracing::warn!(
            ?stuck,
            "teardown proceeding before all cancelled workflow runs settled; \
             a stuck run may resolve via the wrong path"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::test_support::idle_run;
    use switchboard_workflow::{TerminalStatus, WorkflowStepKind};

    /// Captures the most recent emitted (channel, payload) for assertions.
    struct CapturingEmitter {
        last: Mutex<Option<(String, serde_json::Value)>>,
    }
    impl EventEmitter for CapturingEmitter {
        fn emit(&self, name: &str, payload: serde_json::Value) {
            *self.last.lock().unwrap() = Some((name.to_owned(), payload));
        }
    }

    fn register(
        runs: &Arc<Mutex<HashMap<Uuid, ActiveRun>>>,
        run_id: Uuid,
        project_id: ProjectId,
        current_step: usize,
        total_steps: usize,
    ) {
        runs.lock().unwrap().insert(
            run_id,
            ActiveRun {
                cancel: CancellationToken::new(),
                project_id,
                workflow: "w".to_owned(),
                snapshot: RunSnapshot {
                    total_steps,
                    current_step,
                },
                steps: Vec::new(),
                resolved: BTreeMap::new(),
                through_agent_access: false,
                done: Arc::new(tokio::sync::Notify::new()),
            },
        );
    }

    #[test]
    fn a_workflow_name_is_a_name_never_a_path() {
        let env = crate::ops::test_support::TestEnv::new().with_prompts_and_workflows();
        let outside = env.workflows_dir().parent().unwrap().join("outside.yaml");
        std::fs::write(&outside, "name: outside\nsteps: []\n").unwrap();
        for name in ["../outside", "/etc/hosts", "a/b", ".."] {
            let refused = snapshot_workflow(&env.state, name, false);
            assert!(
                matches!(&refused, Err(AppError::InvalidArgument(m)) if m.contains("not a workflow name")),
                "{name}: {refused:?}"
            );
        }
    }

    #[test]
    fn a_built_in_named_without_is_builtin_says_so() {
        let env = crate::ops::test_support::TestEnv::new().with_prompts_and_workflows();
        let refused = snapshot_workflow(&env.state, "review-and-reconcile", false);
        assert!(
            matches!(&refused, Err(AppError::InvalidArgument(m)) if m.contains("is_builtin true")),
            "{refused:?}"
        );
        assert!(snapshot_workflow(&env.state, "review-and-reconcile", true).is_ok());
    }

    #[tokio::test]
    async fn a_run_whose_roster_predates_an_agent_deletion_is_refused_at_registration() {
        let mut env = crate::ops::test_support::TestEnv::new();
        let project_id = env.project("p");
        let removed = env.agent(project_id, "removed");
        env.agent(project_id, "kept");
        crate::commands::open_project_impl(&env.state, project_id).unwrap();

        // The run reads its roster, then the agent is deleted before it
        // registers.
        let (_, _, roster, deletions) = capture_run_snapshot(&env.state, project_id).unwrap();
        assert!(roster.iter().any(|agent| agent.id == removed));
        crate::commands::remove_agent_impl(&env.state, removed)
            .await
            .unwrap();
        let refused = register_live_run(
            &env.state,
            project_id,
            deletions,
            Uuid::now_v7(),
            idle_run(project_id),
        );
        assert!(
            matches!(refused, Err(AppError::WorkflowBlockedByAgentRemoval { .. })),
            "{refused:?}"
        );

        // Read again, the roster no longer holds the agent, and the run starts.
        let (_, _, roster, deletions) = capture_run_snapshot(&env.state, project_id).unwrap();
        assert!(roster.iter().all(|agent| agent.id != removed));
        register_live_run(
            &env.state,
            project_id,
            deletions,
            Uuid::now_v7(),
            idle_run(project_id),
        )
        .unwrap();
    }

    #[test]
    fn a_run_is_refused_unregistered_while_work_intake_is_closed() {
        use crate::lifecycle::IntakeClosed;

        let mut env = crate::ops::test_support::TestEnv::new();
        let project_id = env.project("p");
        for reason in [IntakeClosed::Updating, IntakeClosed::ShuttingDown] {
            env.state.intake.close(reason);
            let refused = register_live_run(
                &env.state,
                project_id,
                0,
                Uuid::now_v7(),
                idle_run(project_id),
            );
            assert!(
                matches!(&refused, Err(AppError::WorkIntakeClosed(r)) if *r == reason),
                "{refused:?}"
            );
            assert!(lock(&env.state.workflow_runs).is_empty());
        }
    }

    #[test]
    fn terminal_progress_reports_the_failing_step_not_total_minus_one() {
        let project_id = Uuid::now_v7();
        let run_id = Uuid::now_v7();
        let runs = Arc::new(Mutex::new(HashMap::new()));
        register(&runs, run_id, project_id, 3, 8);
        let emitter = Arc::new(CapturingEmitter {
            last: Mutex::new(None),
        });
        let sink = ChannelProgressSink::new(
            run_id,
            project_id,
            "w".to_owned(),
            8,
            Arc::clone(&emitter) as Arc<dyn EventEmitter>,
            Arc::clone(&runs),
        );

        sink.emit(WorkflowProgress::Terminal {
            status: TerminalStatus::Failed,
            failed_step: Some(3),
            reason: Some("boom".to_owned()),
        });

        let (channel, payload) = emitter.last.lock().unwrap().clone().unwrap();
        assert_eq!(channel, format!("workflow:{project_id}"));
        // The failing step (3), not `total - 1` (7) — consistent with what
        // `list_workflow_runs` reports for the same run after a refresh.
        assert_eq!(payload["step"], 3);
        assert_eq!(payload["total"], 8);
        assert_eq!(payload["status"], "failed");
        assert_eq!(payload["reason"], "boom");
    }

    #[test]
    fn terminal_progress_for_non_failure_uses_the_latest_step() {
        // Complete/cancelled carry no `failed_step`; the live terminal step then
        // comes from the snapshot's latest `current_step`, not `total - 1`.
        let project_id = Uuid::now_v7();
        let run_id = Uuid::now_v7();
        let runs = Arc::new(Mutex::new(HashMap::new()));
        register(&runs, run_id, project_id, 2, 8);
        let emitter = Arc::new(CapturingEmitter {
            last: Mutex::new(None),
        });
        let sink = ChannelProgressSink::new(
            run_id,
            project_id,
            "w".to_owned(),
            8,
            Arc::clone(&emitter) as Arc<dyn EventEmitter>,
            Arc::clone(&runs),
        );

        sink.emit(WorkflowProgress::Terminal {
            status: TerminalStatus::Cancelled,
            failed_step: None,
            reason: None,
        });

        let (_, payload) = emitter.last.lock().unwrap().clone().unwrap();
        assert_eq!(payload["step"], 2);
        assert_eq!(payload["status"], "cancelled");
    }

    fn slot(input: &str) -> RecipientRef {
        RecipientRef::Slot {
            input: input.to_owned(),
        }
    }
    fn lit(name: &str) -> RecipientRef {
        RecipientRef::Literal {
            name: name.to_owned(),
        }
    }
    fn step(label: &str, recipients: Vec<RecipientRef>) -> WorkflowStepInfo {
        WorkflowStepInfo {
            kind: WorkflowStepKind::Send,
            label: label.to_owned(),
            description: None,
            prompt: None,
            recipients,
            feeds_from: Vec::new(),
        }
    }

    #[test]
    fn resolve_step_display_expands_slots_to_bound_agent_names() {
        let declared = vec![
            step("Fan out", vec![slot("reviewers"), lit("ops")]),
            step("Hand off", vec![slot("worker")]),
            step("Unbound", vec![slot("missing")]),
        ];
        let mut bound = BTreeMap::new();
        bound.insert(
            "reviewers".to_owned(),
            ScopeValue::List(vec!["alice".to_owned(), "bob".to_owned()]),
        );
        bound.insert("worker".to_owned(), ScopeValue::Text("carol".to_owned()));

        let resolved = resolve_step_display(&declared, &bound);
        // `[agent]` slot → one literal per bound name; the literal passes through.
        assert_eq!(
            resolved[0].recipients,
            vec![lit("alice"), lit("bob"), lit("ops")]
        );
        // Single `agent` slot → one literal.
        assert_eq!(resolved[1].recipients, vec![lit("carol")]);
        // An unbound slot is left as-is (declared fallback).
        assert_eq!(resolved[2].recipients, vec![slot("missing")]);
        // Resolution preserves each step's kind (only recipients are rewritten).
        assert!(resolved.iter().all(|s| s.kind == WorkflowStepKind::Send));
    }

    #[test]
    fn classify_run_file_reconstructs_steps_for_failed_and_interrupted() {
        let snapshot = vec![step("Send the review", vec![slot("reviewers")])];
        let started = RunRecord::Started {
            workflow: "w".to_owned(),
            total_steps: 1,
            steps: snapshot.clone(),
            at: chrono::Utc::now(),
        };

        // Failed: terminal present.
        let failed = classify_run_file(
            Uuid::now_v7(),
            &[
                started.clone(),
                RunRecord::Terminal {
                    status: TerminalStatus::Failed,
                    failed_step: Some(0),
                    reason: Some("boom".to_owned()),
                    at: chrono::Utc::now(),
                },
            ],
        )
        .expect("failed run surfaces");
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.steps, snapshot);

        // Interrupted: no terminal record. Same declared snapshot is reconstructed.
        let interrupted =
            classify_run_file(Uuid::now_v7(), &[started]).expect("interrupted run surfaces");
        assert_eq!(interrupted.status, "interrupted");
        assert_eq!(interrupted.steps, snapshot);
    }
}
