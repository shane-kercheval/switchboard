//! End-to-end dispatcher behavior, exercised through the public API as an
//! external consumer would. `MockHarnessAdapter` stands in for a real harness
//! so these run hermetically in `make check` — no subprocess, no real CLI.
//!
//! Compiling as an integration test (`tests/<file>.rs`) means the dispatcher
//! crate is linked here the same way a downstream consumer would link it.
//! If any of these tests accidentally relied on a private item, the compile
//! would fail — a useful external-consumer-contract check on the public
//! surface.
//!
//! These tests drive the actor-model API: `send_message` is fire-and-forget
//! (returns a `MessageId` receipt), and turn/chain completion is awaited
//! deterministically off the event stream via `RecordingEmitter::wait_for*`.
//! Every wait is wrapped in `tokio::time::timeout` so a logic bug surfaces as
//! a bounded timeout rather than hanging the suite.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use switchboard_core::{
    AgentId, AgentRecord, Attachment, AttachmentKind, HarnessKind, SendId, SessionLocator,
};
use switchboard_dispatcher::{
    AwaitableSendOutcome, CancelOutcome, CompactOptions, CompletionResult, ConversationJournal,
    CurrentTurnWait, DispatchContext, DispatchContextFactory, Dispatcher, EventEmitter,
    JournalError, MetadataCache, NoopJournal, NoopMetadataCache, NoopSessionLocatorSink, OnBusy,
    PreflightRefusal, RecordingEmitter, RemoveQueuedMessageError, SelectionSnapshot, SendOptions,
    SendOutcome, SessionLocatorError, SessionLocatorSink, TurnKind, TurnPermit,
};
use switchboard_harness::{
    AdapterEvent, CancelSource, ContentKind, ContextWindowSource, DispatchOptions, FailureKind,
    FindingsReport, HarnessAdapter, MAX_PROMPT_BYTES, MessageId, MockHarnessAdapter, MockScenario,
    RateLimitSource, SessionInventory, SessionMetaSource, ToolFacet, ToolKind, TurnId, TurnOutcome,
    TurnSpend,
};
use tokio::sync::oneshot;
use uuid::Uuid;

/// Default deadline for any `wait_for*` so a logic bug fails as a bounded
/// timeout rather than hanging the suite.
const WAIT: Duration = Duration::from_secs(5);

/// Await an emitter wait-future under the shared timeout, panicking with a
/// snapshot of what *was* recorded if it doesn't resolve in time.
async fn within<F: std::future::Future<Output = ()>>(
    emitter: &RecordingEmitter,
    label: &str,
    fut: F,
) {
    assert!(
        tokio::time::timeout(WAIT, fut).await.is_ok(),
        "timed out waiting for {label}; recorded events: {:?}",
        emitter
            .snapshot()
            .iter()
            .map(|(n, v)| (n.clone(), v["type"].as_str().unwrap_or("?").to_owned()))
            .collect::<Vec<_>>()
    );
}

/// The capturing factory each test builds. It freezes the agent record, the
/// emitter, and the journal, handing the actor a fresh `DispatchContext` per
/// turn — mirroring the app-side factory's contract.
///
/// **Per-actor, not per-send (load-bearing):** the dispatcher uses the factory
/// passed to the *first* `send_message` for an agent and owns it thereafter;
/// later sends to the same actor ignore their passed factory. So a turn's
/// scenario is whatever this one factory hands back. To drive a *sequence* of
/// scenarios across an actor's chained turns (e.g. first turn fails, second
/// streams), the factory pops a scenario per `build`, defaulting to the last
/// once the script is exhausted.
struct TestFactory {
    /// When set, `preflight` refuses with this reason — the start-moment policy
    /// hook. `None` (the default) leaves the trait's always-allow behavior.
    refuse_at_start: Option<String>,
    /// When set, `preflight` signals `entered` and then waits for `release`,
    /// so a test can act while the actor is starting a turn.
    hold_preflight: Option<PreflightHold>,
    /// Pre-built adapters, one popped per turn; the final one sticks for any
    /// further turns. A `MockHarnessAdapter` dispatches via `&self` (fresh
    /// channel per call), so reusing the last Arc across extra turns is safe.
    adapters: Mutex<std::collections::VecDeque<Arc<dyn HarnessAdapter>>>,
    last: Arc<dyn HarnessAdapter>,
    agent: AgentRecord,
    emitter: Arc<dyn EventEmitter>,
    journal: Arc<dyn ConversationJournal>,
    metadata: Arc<dyn MetadataCache>,
    locator_sink: Arc<dyn SessionLocatorSink>,
}

struct PreflightHold {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

impl TestFactory {
    fn new(
        scenario: MockScenario,
        agent: AgentRecord,
        emitter: Arc<RecordingEmitter>,
        journal: Arc<dyn ConversationJournal>,
    ) -> Arc<Self> {
        Self::sequence([scenario], agent, emitter, journal)
    }

    /// Build a factory that hands back adapters for `scenarios` in order across
    /// successive turns; the final scenario's adapter sticks for any further
    /// turns. Lets one actor's chained turns run distinct scenarios (e.g. first
    /// turn fails, second streams) despite the factory being per-actor.
    fn sequence(
        scenarios: impl IntoIterator<Item = MockScenario>,
        agent: AgentRecord,
        emitter: Arc<RecordingEmitter>,
        journal: Arc<dyn ConversationJournal>,
    ) -> Arc<Self> {
        Self::sequence_with_metadata(
            scenarios,
            agent,
            emitter,
            journal,
            Arc::new(NoopMetadataCache),
        )
    }

    /// As [`Self::sequence`], but with an injected [`MetadataCache`] so the
    /// metadata-persistence durability-gate test can capture what the
    /// dispatcher records (or doesn't) per `RateLimitSource`.
    fn sequence_with_metadata(
        scenarios: impl IntoIterator<Item = MockScenario>,
        agent: AgentRecord,
        emitter: Arc<RecordingEmitter>,
        journal: Arc<dyn ConversationJournal>,
        metadata: Arc<dyn MetadataCache>,
    ) -> Arc<Self> {
        Self::sequence_with_locator_sink(
            scenarios,
            agent,
            emitter,
            journal,
            metadata,
            Arc::new(NoopSessionLocatorSink),
        )
    }

    /// As [`Self::sequence`], but with pre-built adapters instead of scenarios,
    /// so a test can inject an adapter that observes dispatcher state at the
    /// moment `dispatch` is called.
    fn with_adapters(
        adapters: impl IntoIterator<Item = Arc<dyn HarnessAdapter>>,
        agent: AgentRecord,
        emitter: Arc<RecordingEmitter>,
        journal: Arc<dyn ConversationJournal>,
    ) -> Arc<Self> {
        let queue: std::collections::VecDeque<Arc<dyn HarnessAdapter>> =
            adapters.into_iter().collect();
        let last = Arc::clone(queue.back().expect("at least one adapter"));
        Arc::new(Self {
            refuse_at_start: None,
            hold_preflight: None,
            adapters: Mutex::new(queue),
            last,
            agent,
            emitter: emitter as Arc<dyn EventEmitter>,
            journal,
            metadata: Arc::new(NoopMetadataCache),
            locator_sink: Arc::new(NoopSessionLocatorSink),
        })
    }

    /// As [`Self::sequence_with_metadata`], but with an injected
    /// [`SessionLocatorSink`] so the runtime-capture tests can capture what the
    /// dispatcher persists (or assert a persist failure fails the turn).
    fn sequence_with_locator_sink(
        scenarios: impl IntoIterator<Item = MockScenario>,
        agent: AgentRecord,
        emitter: Arc<RecordingEmitter>,
        journal: Arc<dyn ConversationJournal>,
        metadata: Arc<dyn MetadataCache>,
        locator_sink: Arc<dyn SessionLocatorSink>,
    ) -> Arc<Self> {
        let queue: std::collections::VecDeque<Arc<dyn HarnessAdapter>> = scenarios
            .into_iter()
            .map(|s| Arc::new(MockHarnessAdapter::with_scenario(s)) as Arc<dyn HarnessAdapter>)
            .collect();
        let last = Arc::clone(queue.back().expect("at least one scenario"));
        Arc::new(Self {
            refuse_at_start: None,
            hold_preflight: None,
            adapters: Mutex::new(queue),
            last,
            agent,
            emitter: emitter as Arc<dyn EventEmitter>,
            journal,
            metadata,
            locator_sink,
        })
    }
}

impl DispatchContextFactory for TestFactory {
    fn selection_snapshot(&self) -> Option<SelectionSnapshot> {
        Some(SelectionSnapshot {
            model: self.agent.model.clone(),
            effort: self.agent.effort.clone(),
            compaction_limit: self.agent.compaction_limit.clone(),
        })
    }

    fn preflight<'a>(
        &'a self,
        _agent: &'a AgentRecord,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TurnPermit, PreflightRefusal>> + Send + 'a>,
    > {
        Box::pin(async move {
            if let Some(hold) = &self.hold_preflight {
                hold.entered.notify_one();
                hold.release.notified().await;
            }
            match &self.refuse_at_start {
                Some(reason) => Err(PreflightRefusal::new(reason.clone())),
                None => Ok(TurnPermit::none()),
            }
        })
    }

    fn build(&self, _send_id: SendId) -> DispatchContext {
        let adapter = {
            let mut q = self.adapters.lock().unwrap();
            if q.len() > 1 {
                q.pop_front().unwrap()
            } else {
                Arc::clone(&self.last)
            }
        };
        DispatchContext {
            adapter,
            cwd: PathBuf::from("/tmp/project"),
            agent: self.agent.clone(),
            emitter: Arc::clone(&self.emitter),
            options: DispatchOptions::default(),
            journal: Arc::clone(&self.journal),
            metadata: Arc::clone(&self.metadata),
            locator_sink: Arc::clone(&self.locator_sink),
        }
    }

    fn idle_emitter(&self) -> Arc<dyn EventEmitter> {
        Arc::clone(&self.emitter)
    }
}

/// Captures journal calls so tests can assert the send/outcome partition
/// (send at turn-start for every turn; outcome only for non-completed turns).
#[derive(Default)]
struct RecordingJournal {
    sends: Mutex<Vec<(TurnId, String, Vec<Attachment>)>>,
    outcomes: Mutex<Vec<(TurnId, TurnOutcome)>>,
    links: Mutex<Vec<(TurnId, String)>>,
    /// Number of upcoming `record_link` calls to fail (report not-persisted,
    /// record nothing). Drives the early-write-fails → terminal-retry test.
    link_failures_remaining: Mutex<u32>,
}

impl ConversationJournal for RecordingJournal {
    fn record_send(
        &self,
        turn_id: TurnId,
        _agent_id: AgentId,
        prompt: &str,
        attachments: &[Attachment],
        _at: DateTime<Utc>,
    ) -> Result<(), JournalError> {
        self.sends
            .lock()
            .unwrap()
            .push((turn_id, prompt.to_owned(), attachments.to_vec()));
        Ok(())
    }
    fn record_outcome(
        &self,
        turn_id: TurnId,
        _agent_id: AgentId,
        outcome: &TurnOutcome,
        _started_at: DateTime<Utc>,
        _ended_at: DateTime<Utc>,
    ) {
        self.outcomes
            .lock()
            .unwrap()
            .push((turn_id, outcome.clone()));
    }
    fn record_link(
        &self,
        turn_id: TurnId,
        _agent_id: AgentId,
        hydration_key: &str,
        _at: DateTime<Utc>,
    ) -> bool {
        let mut failures = self.link_failures_remaining.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return false;
        }
        self.links
            .lock()
            .unwrap()
            .push((turn_id, hydration_key.to_owned()));
        true
    }
}

/// Captures metadata-cache calls so the durability-gate tests can assert the
/// dispatcher persists `StreamOnly` rate-limit payloads (skipping
/// `SessionFileBacked` ones) and `StreamOnly` context windows, with a
/// roughly-now `captured_at`.
/// One recorded `record_turn_spend` call: agent, the message-id join key, the
/// turn's cost, the overage snapshot, and the capture time.
type TurnSpendCall = (AgentId, String, Option<f64>, TurnSpend, DateTime<Utc>);
type ContextWindowCall = (AgentId, u32, String, String, DateTime<Utc>);
type InventoryCall = (AgentId, SessionInventory, DateTime<Utc>);
type RateLimitCall = (AgentId, serde_json::Value, Option<String>, DateTime<Utc>);

#[derive(Default)]
struct RecordingMetadataCache {
    calls: Mutex<Vec<RateLimitCall>>,
    context_window_calls: Mutex<Vec<ContextWindowCall>>,
    /// `record_compaction_window` calls: agent, window, model, boundary id, time.
    compaction_window_calls: Mutex<Vec<ContextWindowCall>>,
    turn_spend_calls: Mutex<Vec<TurnSpendCall>>,
    inventory_calls: Mutex<Vec<InventoryCall>>,
}

impl MetadataCache for RecordingMetadataCache {
    fn record_rate_limit(
        &self,
        agent_id: AgentId,
        info: serde_json::Value,
        model: Option<String>,
        captured_at: DateTime<Utc>,
    ) {
        self.calls
            .lock()
            .unwrap()
            .push((agent_id, info, model, captured_at));
    }

    fn record_context_window(
        &self,
        agent_id: AgentId,
        context_window: u32,
        model: String,
        message_id: String,
        captured_at: DateTime<Utc>,
    ) {
        self.context_window_calls.lock().unwrap().push((
            agent_id,
            context_window,
            model,
            message_id,
            captured_at,
        ));
    }

    fn record_compaction_window(
        &self,
        agent_id: AgentId,
        context_window: u32,
        model: String,
        boundary_id: String,
        captured_at: DateTime<Utc>,
    ) {
        self.compaction_window_calls.lock().unwrap().push((
            agent_id,
            context_window,
            model,
            boundary_id,
            captured_at,
        ));
    }

    fn record_inventory(
        &self,
        agent_id: AgentId,
        inventory: SessionInventory,
        captured_at: DateTime<Utc>,
    ) {
        self.inventory_calls
            .lock()
            .unwrap()
            .push((agent_id, inventory, captured_at));
    }

    fn record_turn_spend(
        &self,
        agent_id: AgentId,
        message_id: String,
        total_cost_usd: Option<f64>,
        spend: TurnSpend,
        captured_at: DateTime<Utc>,
    ) {
        self.turn_spend_calls.lock().unwrap().push((
            agent_id,
            message_id,
            total_cost_usd,
            spend,
            captured_at,
        ));
    }
}

/// A journal whose fail-closed `record_send` always errors — used to assert
/// the dispatcher refuses to start a turn it can't persist.
struct FailingJournal;

impl ConversationJournal for FailingJournal {
    fn record_send(
        &self,
        _turn_id: TurnId,
        _agent_id: AgentId,
        _prompt: &str,
        _attachments: &[Attachment],
        _at: DateTime<Utc>,
    ) -> Result<(), JournalError> {
        Err(JournalError("disk on fire".into()))
    }
    fn record_outcome(
        &self,
        _: TurnId,
        _: AgentId,
        _: &TurnOutcome,
        _: DateTime<Utc>,
        _: DateTime<Utc>,
    ) {
    }
    fn record_link(&self, _: TurnId, _: AgentId, _: &str, _: DateTime<Utc>) -> bool {
        true
    }
}

/// Records every captured locator the dispatcher persists, so tests can assert
/// the sink fired once per capture event (and is never deduped).
#[derive(Default)]
struct RecordingLocatorSink {
    persisted: Mutex<Vec<(AgentId, SessionLocator)>>,
}

impl SessionLocatorSink for RecordingLocatorSink {
    fn persist(
        &self,
        agent_id: AgentId,
        locator: SessionLocator,
    ) -> Result<(), SessionLocatorError> {
        self.persisted.lock().unwrap().push((agent_id, locator));
        Ok(())
    }
}

/// A locator sink that always fails — used to assert a first-capture persist
/// failure fails the turn (the load-bearing distinction from `MetadataCache`).
struct FailingLocatorSink;

impl SessionLocatorSink for FailingLocatorSink {
    fn persist(&self, _: AgentId, _: SessionLocator) -> Result<(), SessionLocatorError> {
        Err(SessionLocatorError("registry on fire".into()))
    }
}

fn agent_record() -> AgentRecord {
    AgentRecord {
        model: None,
        effort: None,
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "test-agent".to_owned(),
        harness: HarnessKind::ClaudeCode,
        session_locator: Some(SessionLocator::Uuid(Uuid::now_v7())),
        created_at: Utc::now(),
    }
}

fn noop_journal() -> Arc<dyn ConversationJournal> {
    Arc::new(NoopJournal)
}

fn event_type(value: &serde_json::Value) -> &str {
    value["type"].as_str().expect("event has type tag")
}

fn extract_turn_id(value: &serde_json::Value) -> TurnId {
    let s = value["turn_id"].as_str().expect("event has turn_id");
    Uuid::parse_str(s).expect("turn_id parses as UUID")
}

fn extract_message_id(value: &serde_json::Value) -> MessageId {
    let s = value["message_id"].as_str().expect("event has message_id");
    Uuid::parse_str(s).expect("message_id parses as UUID")
}

/// Unwrap an `Accepted` send outcome to its message id (the Enqueue path never
/// returns `Busy`).
fn accepted(outcome: SendOutcome) -> MessageId {
    match outcome {
        SendOutcome::Accepted(id) => id,
        SendOutcome::Busy => panic!("expected Accepted, got Busy"),
    }
}

/// Count emitted events of a given wire `type`.
fn count_type(events: &[(String, serde_json::Value)], ty: &str) -> usize {
    events.iter().filter(|(_, v)| event_type(v) == ty).count()
}

/// Wraps a mock adapter and records that `dispatch` was reached — the only
/// observable that answers "did the dispatcher wait before spawning?", since the
/// wait happens immediately before this call.
struct DispatchRecordingAdapter {
    inner: MockHarnessAdapter,
    dispatched: Arc<Mutex<bool>>,
}

type RecordedSelection = (Option<String>, Option<String>);

struct SelectionRecordingAdapter {
    inner: MockHarnessAdapter,
    selections: Arc<Mutex<Vec<RecordedSelection>>>,
}

#[async_trait::async_trait]
impl HarnessAdapter for SelectionRecordingAdapter {
    fn probe(&self) -> Result<(), switchboard_harness::DispatchError> {
        self.inner.probe()
    }

    fn version(&self) -> Option<String> {
        self.inner.version()
    }

    async fn dispatch(
        &self,
        agent: &AgentRecord,
        cwd: &std::path::Path,
        prompt: &str,
        turn_id: TurnId,
        options: DispatchOptions,
    ) -> Result<switchboard_harness::EventStream, switchboard_harness::DispatchError> {
        self.selections
            .lock()
            .unwrap()
            .push((agent.model.clone(), agent.effort.clone()));
        self.inner
            .dispatch(agent, cwd, prompt, turn_id, options)
            .await
    }
}

#[async_trait::async_trait]
impl HarnessAdapter for DispatchRecordingAdapter {
    fn probe(&self) -> Result<(), switchboard_harness::DispatchError> {
        self.inner.probe()
    }

    fn version(&self) -> Option<String> {
        self.inner.version()
    }

    async fn dispatch(
        &self,
        agent: &AgentRecord,
        cwd: &std::path::Path,
        prompt: &str,
        turn_id: TurnId,
        options: DispatchOptions,
    ) -> Result<switchboard_harness::EventStream, switchboard_harness::DispatchError> {
        *self.dispatched.lock().unwrap() = true;
        self.inner
            .dispatch(agent, cwd, prompt, turn_id, options)
            .await
    }
}

/// One turn per dispatch whose stream the test ends: each driven turn's events
/// come from a channel whose sender the test holds, so the test decides the
/// instant the turn's stream ends. A dispatch past the driven turns completes
/// at once. Records every prompt it is handed.
struct DrivenAdapter {
    turns: Mutex<std::collections::VecDeque<tokio::sync::mpsc::UnboundedReceiver<AdapterEvent>>>,
    prompts: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl HarnessAdapter for DrivenAdapter {
    fn probe(&self) -> Result<(), switchboard_harness::DispatchError> {
        Ok(())
    }

    fn version(&self) -> Option<String> {
        None
    }

    async fn dispatch(
        &self,
        _agent: &AgentRecord,
        _cwd: &std::path::Path,
        prompt: &str,
        turn_id: TurnId,
        _options: DispatchOptions,
    ) -> Result<switchboard_harness::EventStream, switchboard_harness::DispatchError> {
        self.prompts.lock().unwrap().push(prompt.to_owned());
        let driven = self.turns.lock().unwrap().pop_front();
        Ok(match driven {
            Some(events) => Box::pin(futures::stream::unfold(events, |mut events| async move {
                events.recv().await.map(|event| (event, events))
            })),
            None => Box::pin(futures::stream::iter([completed_turn_end(turn_id)])),
        })
    }
}

/// A completed turn's terminal event.
fn completed_turn_end(turn_id: TurnId) -> AdapterEvent {
    AdapterEvent::TurnEnd {
        turn_id,
        outcome: TurnOutcome::Completed,
        ended_at: Utc::now(),
        usage: None,
        context_window_source: None,
        stable_message_id: None,
        first_message_id: None,
        spend: None,
        model: None,
        effort: None,
    }
}

/// What waits behind the first turn when it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Behind {
    /// Nothing: the agent is free once the first turn ends.
    Nothing,
    /// "second", whose turn completes as soon as it starts.
    Message,
    /// "second", whose turn runs until the test ends it, so a command the old
    /// ordering read during that turn is seen acting on it.
    HeldMessage,
}

/// An agent whose first turn runs with its stream held open by the test, and
/// what [`Behind`] says waits behind it.
struct QueuedBehindATurn {
    dispatcher: Arc<Dispatcher>,
    emitter: Arc<RecordingEmitter>,
    agent: AgentRecord,
    factory: Arc<TestFactory>,
    /// Ends the first turn's stream when sent its terminal and dropped.
    first_turn: Option<tokio::sync::mpsc::UnboundedSender<AdapterEvent>>,
    first_turn_id: TurnId,
    /// The same for "second", when it is held.
    second_turn: Option<tokio::sync::mpsc::UnboundedSender<AdapterEvent>>,
    /// "second"'s send and message ids, when it is queued.
    queued: Option<(SendId, MessageId)>,
    prompts: Arc<Mutex<Vec<String>>>,
}

async fn queued_behind_a_turn() -> QueuedBehindATurn {
    a_turn_with(Behind::Message).await
}

async fn a_turn_with(behind: Behind) -> QueuedBehindATurn {
    let (first_turn, events) = tokio::sync::mpsc::unbounded_channel();
    let mut driven = std::collections::VecDeque::from([events]);
    let second_turn = (behind == Behind::HeldMessage).then(|| {
        let (second_turn, events) = tokio::sync::mpsc::unbounded_channel();
        driven.push_back(events);
        second_turn
    });
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn HarnessAdapter> = Arc::new(DrivenAdapter {
        turns: Mutex::new(driven),
        prompts: Arc::clone(&prompts),
    });
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::with_adapters(
        [adapter],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );
    accepted(
        dispatcher
            .send_message(
                agent.id,
                "first",
                vec![],
                Uuid::now_v7(),
                Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
                OnBusy::Enqueue,
            )
            .await,
    );
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    let first_turn_id = emitter
        .snapshot()
        .iter()
        .find(|(_, v)| event_type(v) == "turn_start")
        .map(|(_, v)| extract_turn_id(v))
        .expect("the first turn started");
    let queued = if behind == Behind::Nothing {
        None
    } else {
        let queued_send = Uuid::now_v7();
        let queued_message = accepted(
            dispatcher
                .send_message(
                    agent.id,
                    "second",
                    vec![],
                    queued_send,
                    Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
                    OnBusy::Enqueue,
                )
                .await,
        );
        Some((queued_send, queued_message))
    };
    QueuedBehindATurn {
        dispatcher,
        emitter,
        agent,
        factory,
        first_turn: Some(first_turn),
        first_turn_id,
        second_turn,
        queued,
        prompts,
    }
}

impl QueuedBehindATurn {
    /// End the first turn: its terminal, then the end of its stream. Called
    /// with no `.await` before the next command is sent, so on the test's
    /// single-threaded runtime the actor finds the stream's end and that
    /// command both ready at once, and its stream-first `select!` leaves the
    /// turn without reading the command.
    fn end_first_turn(&mut self) {
        let first_turn = self.first_turn.take().expect("the first turn is running");
        first_turn
            .send(completed_turn_end(self.first_turn_id))
            .unwrap();
    }

    /// End a held "second" once its turn has started.
    async fn end_second_turn(&mut self) {
        within(
            &self.emitter,
            "the second turn_start",
            self.emitter.wait_for_type("turn_start", 2),
        )
        .await;
        let second_turn_id = self
            .emitter
            .snapshot()
            .iter()
            .filter(|(_, v)| event_type(v) == "turn_start")
            .nth(1)
            .map(|(_, v)| extract_turn_id(v))
            .expect("the second turn started");
        let second_turn = self.second_turn.take().expect("the second turn is held");
        second_turn
            .send(completed_turn_end(second_turn_id))
            .unwrap();
    }

    fn queued_send(&self) -> SendId {
        self.queued.expect("a message is queued").0
    }

    fn queued_message(&self) -> MessageId {
        self.queued.expect("a message is queued").1
    }

    async fn until_idle(&self) {
        within(
            &self.emitter,
            "agent_idle",
            self.emitter.wait_for_type("agent_idle", 1),
        )
        .await;
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

/// The outcome status of each turn that ended, in order.
fn turn_outcomes(events: &[(String, serde_json::Value)]) -> Vec<String> {
    events
        .iter()
        .filter(|(_, v)| event_type(v) == "turn_end")
        .map(|(_, v)| v["outcome"]["status"].as_str().unwrap_or("?").to_owned())
        .collect()
}

/// Emits one turn that delivers a code review through a findings tool call and
/// then replies `ack` — the event shape a real Claude review turn produces.
/// Test-only rather than a `MockScenario`, which ships in the app.
struct ReviewTurnAdapter;

const REVIEW_TEXT: &str = "**Code review · 1 finding**\n\n1. `a.rs:3`\n   Probe finding.";

#[async_trait::async_trait]
impl HarnessAdapter for ReviewTurnAdapter {
    fn probe(&self) -> Result<(), switchboard_harness::DispatchError> {
        Ok(())
    }

    fn version(&self) -> Option<String> {
        None
    }

    async fn dispatch(
        &self,
        _agent: &AgentRecord,
        _cwd: &std::path::Path,
        _prompt: &str,
        turn_id: TurnId,
        _options: DispatchOptions,
    ) -> Result<switchboard_harness::EventStream, switchboard_harness::DispatchError> {
        let review = ToolFacet::Findings(Box::new(FindingsReport {
            level: None,
            findings: Vec::new(),
            text: REVIEW_TEXT.to_owned(),
        }));
        let events = vec![
            AdapterEvent::ToolStarted {
                turn_id,
                tool_use_id: "toolu_review".to_owned(),
                kind: ToolKind::Builtin,
                name: "ReportFindings".to_owned(),
                input: serde_json::json!({}),
                facet: review,
            },
            AdapterEvent::ToolCompleted {
                turn_id,
                tool_use_id: "toolu_review".to_owned(),
                output: "1 finding reported.".to_owned(),
                is_error: false,
            },
            // The parser bakes the separator into the first chunk after a
            // successful review.
            AdapterEvent::ContentChunk {
                turn_id,
                kind: ContentKind::Text,
                text: "\n\nack".to_owned(),
            },
            AdapterEvent::TurnEnd {
                turn_id,
                outcome: TurnOutcome::Completed,
                ended_at: Utc::now(),
                usage: None,
                context_window_source: None,
                stable_message_id: None,
                first_message_id: None,
                spend: None,
                model: None,
                effort: None,
            },
        ];
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

/// A turn must not be spawned while the harness PATH is still being read.
///
/// Detection recovers from a provisional answer — a completion event re-probes
/// every surface. A *running agent* cannot: it inherits the PATH it was spawned
/// with for the whole turn, so an agent that shells out to something outside the
/// fallback directories fails partway through with no explanation. The
/// dispatcher's bounded wait is the only thing preventing that, and its absence
/// is silent.
///
/// Readiness is injected rather than driven through the real resolver: doing the
/// latter would make this assert how fast the developer's login shell starts —
/// failing on exactly the slow-shell machines the feature exists for — and would
/// perturb every sibling test in this binary through the shared global.
#[tokio::test]
async fn dispatch_waits_for_the_path_to_settle_before_spawning() {
    let spawned = Arc::new(Mutex::new(false));
    let adapter: Arc<dyn HarnessAdapter> = Arc::new(DispatchRecordingAdapter {
        inner: MockHarnessAdapter::with_scenario(MockScenario::Streaming),
        dispatched: Arc::clone(&spawned),
    });

    // Readiness that reports settled only once released — the cold-launch
    // sequence, under the test's control. A watch channel rather than a
    // one-shot: the injected source is process-global, so a turn from a
    // concurrently-running sibling test can call it too, and a consumable
    // signal would let that caller steal the release — this test's own turn
    // would then dispatch immediately and the parked assertion below would
    // flake. Every caller of a watch waits for the same release.
    let (settle_tx, settle_rx) = tokio::sync::watch::channel(false);
    let _readiness = switchboard_dispatcher::set_path_readiness_for_test(Arc::new(move || {
        let mut rx = settle_rx.clone();
        Box::pin(async move {
            while !*rx.borrow_and_update() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
            switchboard_harness::subprocess::PathSource::LoginShell
        })
    }));

    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::with_adapters(
        [adapter],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    accepted(
        dispatcher
            .send_message(
                agent.id,
                "hello",
                vec![],
                Uuid::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );

    // Parked on readiness: the adapter must not have been reached.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !*spawned.lock().unwrap(),
        "the agent was spawned before the PATH settled; it would run the whole \
         turn against a best-guess PATH with no way to correct it"
    );

    settle_tx
        .send(true)
        .expect("readiness receiver still alive");
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    // And once released it proceeds — a wait that never completed would be just
    // as broken as one that never happened.
    assert!(*spawned.lock().unwrap(), "dispatch never ran");
}

#[tokio::test]
async fn send_message_emits_turn_start_before_content_chunks() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let message_id = accepted(
        dispatcher
            .send_message(
                agent.id,
                "hello",
                vec![],
                Uuid::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );

    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    // MockScenario::Streaming → 3 chunks + TurnEnd, plus dispatcher's
    // TurnStart and dispatcher's AgentIdle = 6.
    assert_eq!(events.len(), 6);
    assert_eq!(event_type(&events[0].1), "turn_start");
    assert_eq!(event_type(&events[1].1), "content_chunk");
    assert_eq!(event_type(&events[2].1), "content_chunk");
    assert_eq!(event_type(&events[3].1), "content_chunk");
    assert_eq!(event_type(&events[4].1), "turn_end");
    assert_eq!(event_type(&events[5].1), "agent_idle");

    let expected_channel = format!("agent:{}", agent.id);
    for (name, _) in &events {
        assert_eq!(name, &expected_channel);
    }

    // TurnStart carries the message_id returned by send.
    assert_eq!(
        extract_message_id(&events[0].1),
        message_id,
        "TurnStart.message_id correlates to the accepted send"
    );

    // turn_id is consistent across the whole sequence — across turn-scoped
    // variants only. AgentIdle is agent-scoped and carries `agent_id`
    // instead of `turn_id`, so it's excluded from this check.
    let turn_id = extract_turn_id(&events[0].1);
    for (_, payload) in &events {
        if event_type(payload) == "agent_idle" {
            continue;
        }
        assert_eq!(extract_turn_id(payload), turn_id);
    }

    // started_at is a parseable RFC3339 timestamp.
    let started_at = events[0].1["started_at"].as_str().expect("started_at");
    assert!(DateTime::parse_from_rfc3339(started_at).is_ok());
}

#[tokio::test]
async fn second_send_to_busy_agent_enqueues_and_auto_dispatches() {
    // Under the actor, a second send while busy ENQUEUES (Enqueue path) and
    // auto-dispatches after the first turn ends: two TurnStart/TurnEnd cycles,
    // FIFO. (Re-expresses the old `concurrent_send_to_same_agent_returns_busy`
    // for the queueing semantics — Busy is no longer the Enqueue outcome.)
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let first = accepted(
        dispatcher
            .send_message(
                agent.id,
                "first",
                vec![],
                Uuid::now_v7(),
                Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
                OnBusy::Enqueue,
            )
            .await,
    );
    let second = accepted(
        dispatcher
            .send_message(
                agent.id,
                "second",
                vec![],
                Uuid::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );

    // Both turns run to completion: two turn_start, two turn_end, one final idle.
    within(
        &emitter,
        "both turns + idle",
        emitter.wait_for(|e| count_type(e, "agent_idle") >= 1 && count_type(e, "turn_start") >= 2),
    )
    .await;

    let events = emitter.snapshot();
    let turn_starts: Vec<MessageId> = events
        .iter()
        .filter(|(_, v)| event_type(v) == "turn_start")
        .map(|(_, v)| extract_message_id(v))
        .collect();
    assert_eq!(turn_starts, vec![first, second], "FIFO dispatch order");
    assert_eq!(count_type(&events, "turn_end"), 2);
    assert_eq!(
        count_type(&events, "agent_idle"),
        1,
        "exactly one AgentIdle after the chain drains"
    );
}

#[tokio::test]
async fn concurrent_send_to_different_agents_both_succeed() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent_a = agent_record();
    let agent_b = agent_record();
    let factory_a = TestFactory::new(
        MockScenario::Streaming,
        agent_a.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );
    let factory_b = TestFactory::new(
        MockScenario::Streaming,
        agent_b.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent_a.id,
            "A's prompt",
            vec![],
            Uuid::now_v7(),
            factory_a,
            OnBusy::Enqueue,
        )
        .await;
    dispatcher
        .send_message(
            agent_b.id,
            "B's prompt",
            vec![],
            Uuid::now_v7(),
            factory_b,
            OnBusy::Enqueue,
        )
        .await;

    // Two actors → two idles.
    within(
        &emitter,
        "two agent_idles",
        emitter.wait_for_type("agent_idle", 2),
    )
    .await;

    // Events on each agent's channel — no cross-contamination.
    let channel_a = format!("agent:{}", agent_a.id);
    let channel_b = format!("agent:{}", agent_b.id);
    let events = emitter.snapshot();
    let a_count = events.iter().filter(|(n, _)| n == &channel_a).count();
    let b_count = events.iter().filter(|(n, _)| n == &channel_b).count();
    // Per channel: TurnStart + 3 ContentChunks + TurnEnd + AgentIdle = 6.
    assert_eq!(a_count, 6);
    assert_eq!(b_count, 6);
    // Total = sum of per-channel counts — proves no events leaked to a
    // phantom third channel (which would be silently allowed by the
    // per-channel asserts alone).
    assert_eq!(events.len(), 12);
}

#[tokio::test]
async fn panic_in_producer_recovers_and_a_later_send_completes() {
    // MockScenario::Panic kills the producer task mid-stream without an adapter
    // terminal. The dispatcher synthesizes a failed terminal, and the actor
    // remains usable for a subsequent send to the same agent.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    // One per-actor factory: the first turn panics and the second streams. The
    // actor must recover from the panicked producer and run the healthy turn.
    let factory = TestFactory::sequence(
        [MockScenario::Panic, MockScenario::Streaming],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "will panic",
            vec![],
            Uuid::now_v7(),
            Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;

    // The panicked turn starts, receives a dispatcher-synthesized failed
    // terminal, and then drains to AgentIdle.
    within(
        &emitter,
        "agent_idle after panic",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let first_events = emitter.snapshot();
    assert!(
        first_events
            .iter()
            .any(|(_, v)| event_type(v) == "turn_start"),
        "TurnStart should have been emitted before the producer panicked"
    );
    let first_terminal = first_events
        .iter()
        .find(|(_, value)| event_type(value) == "turn_end")
        .expect("the dispatcher synthesizes a terminal after producer panic");
    assert_eq!(first_terminal.1["outcome"]["status"], "failed");

    // A fresh, healthy send to the same agent runs to completion — the actor is
    // usable again, not stuck.
    dispatcher
        .send_message(
            agent.id,
            "now works",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "second agent_idle",
        emitter.wait_for_type("agent_idle", 2),
    )
    .await;
    assert_eq!(
        count_type(&emitter.snapshot(), "turn_end"),
        2,
        "both the recovered panic and later healthy send produce one terminal"
    );
}

#[tokio::test]
async fn truncated_stream_without_turn_end_synthesizes_failed_terminal() {
    // Fault-injection: MockScenario::TruncatedStream emits chunks and drops the
    // sender without TurnEnd — a deliberate contract violation. The dispatcher
    // synthesizes a `Failed` terminal so there is one truncation semantics for
    // every send (awaited and non-awaited alike): the compose-bar path renders
    // a failed turn instead of silently returning to idle, which had read as a
    // successful empty turn. AgentIdle still follows (state recovery).
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let journal = Arc::new(RecordingJournal::default());
    let factory = TestFactory::new(
        MockScenario::TruncatedStream,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );

    dispatcher
        .send_message(
            agent.id,
            "prompt",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    let kinds: Vec<&str> = events.iter().map(|(_, v)| event_type(v)).collect();
    assert_eq!(kinds.first().copied(), Some("turn_start"));
    let terminal = events
        .iter()
        .find(|(_, v)| event_type(v) == "turn_end")
        .expect("truncation now synthesizes a terminal turn_end");
    assert_eq!(
        terminal.1["outcome"]["status"], "failed",
        "the synthesized terminal is a failed outcome"
    );
    assert_eq!(kinds.last().copied(), Some("agent_idle"));
    // A non-completed terminal writes one outcome marker to the journal.
    assert_eq!(
        journal.outcomes.lock().unwrap().len(),
        1,
        "the synthesized failed terminal journals an outcome marker"
    );
}

#[tokio::test]
async fn workflow_send_emits_user_message_after_journal_before_turn_start() {
    // A backend-originated workflow send has no frontend optimistic user turn, so
    // the dispatcher surfaces a live UserMessage for it — emitted past the
    // fail-closed `record_send` and before TurnStart, so live == the reloaded
    // journal view by construction.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::new(RecordingJournal::default()) as Arc<dyn ConversationJournal>,
    );

    let send_id = Uuid::now_v7();
    let _ = dispatcher
        .send_workflow_message_awaiting_completion(
            agent.id,
            "review this diff",
            vec![],
            send_id,
            Uuid::now_v7(),
            factory,
        )
        .await;

    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    let user_msgs: Vec<_> = events
        .iter()
        .filter(|(_, v)| event_type(v) == "user_message")
        .collect();
    assert_eq!(
        user_msgs.len(),
        1,
        "exactly one UserMessage for the workflow send"
    );
    assert_eq!(
        user_msgs[0].1["send_id"].as_str(),
        Some(send_id.to_string().as_str()),
        "UserMessage carries the originating send_id (for fan-out grouping)"
    );
    assert_eq!(user_msgs[0].1["text"].as_str(), Some("review this diff"));

    // Ordering: the UserMessage is emitted after the journal write but before the
    // turn's TurnStart.
    let um = events
        .iter()
        .position(|(_, v)| event_type(v) == "user_message")
        .unwrap();
    let ts = events
        .iter()
        .position(|(_, v)| event_type(v) == "turn_start")
        .unwrap();
    assert!(um < ts, "UserMessage precedes TurnStart");
}

#[tokio::test]
async fn workflow_send_runs_under_the_message_id_its_caller_chose() {
    // The app registers a workflow send's message id with its send ledger
    // before dispatching, so the turn's first event must carry that id, not
    // one the dispatcher minted.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::new(RecordingJournal::default()) as Arc<dyn ConversationJournal>,
    );

    let message_id = Uuid::now_v7();
    let outcome = dispatcher
        .send_workflow_message_awaiting_completion(
            agent.id,
            "review this diff",
            vec![],
            Uuid::now_v7(),
            message_id,
            factory,
        )
        .await;
    let AwaitableSendOutcome::Accepted {
        message_id: accepted,
        ..
    } = outcome
    else {
        panic!("an idle agent accepts the workflow send");
    };
    assert_eq!(accepted, message_id, "the receipt names the caller's id");

    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let events = emitter.snapshot();
    let turn_start = events
        .iter()
        .find(|(_, v)| event_type(v) == "turn_start")
        .expect("the turn started");
    assert_eq!(
        turn_start.1["message_id"].as_str(),
        Some(message_id.to_string().as_str()),
        "the turn's first event carries the caller's id"
    );
}

#[tokio::test]
async fn manual_send_emits_no_user_message() {
    // A manual send's user turn is created optimistically by the frontend, so the
    // dispatcher must not also emit a UserMessage (it would double-render).
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let _ = dispatcher
        .send_message_awaiting_completion(agent.id, "hi", vec![], Uuid::now_v7(), factory)
        .await;

    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert_eq!(
        count_type(&emitter.snapshot(), "user_message"),
        0,
        "a manual send emits no UserMessage"
    );
}

#[tokio::test]
async fn an_agent_mid_teardown_is_not_safe_to_fork_from() {
    // `running_turn_kind` reports a shutting-down agent as not running — correct
    // for completed-only forwarding, wrong for the fork gate. A slot flips to
    // `Closing` before cancellation and drain finish, so the agent can still be
    // writing its session file; copying it then yields the synthesized
    // "No response requested." branch the gate exists to prevent.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    // `AwaitCancellation` holds the turn open, so "running" is a state the test
    // can observe rather than race.
    let factory = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::new(RecordingJournal::default()) as Arc<dyn ConversationJournal>,
    );

    // An agent with no actor at all is safe — nothing of ours writes its session.
    assert!(dispatcher.is_safe_to_fork_from(agent.id).await);

    dispatcher
        .send_message(
            agent.id,
            "long one",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    assert!(
        !dispatcher.is_safe_to_fork_from(agent.id).await,
        "a running agent is not safe to fork from"
    );

    // And the distinction that matters: the plain running-check and the fork
    // check disagree by design once teardown starts, which is why the fork gate
    // needs its own question rather than reusing the forwarding one.
    assert!(
        dispatcher.running_turn_kind(agent.id).await == Some(TurnKind::Send),
        "precondition: the turn is genuinely running"
    );

    dispatcher
        .shutdown_agent(agent.id, CancelSource::User)
        .await;
}

#[tokio::test]
async fn a_start_moment_refusal_stops_the_turn_before_anything_durable() {
    // The dispatcher is the only component that knows when a *queued* item
    // becomes a real turn, which is why the policy hook lives here: a caller's
    // pre-enqueue check answers a question that can go stale while the item
    // waits. A refusal must leave no durable trace — same posture as the
    // fail-closed journal write it sits beside — and must not wedge the agent:
    // it goes idle rather than parking. (This drives a single fail-fast workflow
    // item, so it proves "no durable trace, no wedge" — not backlog draining,
    // which the app-level queued-race test covers.)
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let journal = Arc::new(RecordingJournal::default());
    let mut factory = TestFactory::sequence(
        [MockScenario::Streaming],
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );
    Arc::get_mut(&mut factory).unwrap().refuse_at_start = Some(
        "alice is busy — its conversation must stop changing before you can branch".to_owned(),
    );

    let _ = dispatcher
        .send_workflow_message_awaiting_completion(
            agent.id,
            "would fork a busy parent",
            vec![],
            Uuid::now_v7(),
            Uuid::now_v7(),
            factory,
        )
        .await;

    within(
        &emitter,
        "message_failed",
        emitter.wait_for_type("message_failed", 1),
    )
    .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    assert_eq!(
        count_type(&events, "turn_start"),
        0,
        "a refused turn never starts"
    );
    assert_eq!(
        count_type(&events, "user_message"),
        0,
        "nothing durable was written, so no live user message either"
    );
    assert!(
        journal.sends.lock().unwrap().is_empty(),
        "the refusal must precede the journal write, leaving no send to reconstruct on reload"
    );
}

#[tokio::test]
async fn workflow_send_journal_failure_suppresses_user_message() {
    // `record_send` is fail-closed: a journal write failure surfaces MessageFailed
    // and starts no turn — and must emit no live UserMessage, since a send that
    // isn't durable has no row for a reload to reconstruct (live == reload).
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::new(FailingJournal) as Arc<dyn ConversationJournal>,
    );

    let _ = dispatcher
        .send_workflow_message_awaiting_completion(
            agent.id,
            "never durable",
            vec![],
            Uuid::now_v7(),
            Uuid::now_v7(),
            factory,
        )
        .await;

    within(
        &emitter,
        "message_failed",
        emitter.wait_for_type("message_failed", 1),
    )
    .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    assert_eq!(
        count_type(&events, "user_message"),
        0,
        "a journal-write failure suppresses the live UserMessage"
    );
    assert_eq!(
        count_type(&events, "turn_start"),
        0,
        "no turn starts when the journal write fails"
    );
}

#[tokio::test]
async fn dispatch_failure_emits_message_failed_no_turn_start_and_stays_usable() {
    // MockScenario::DispatchFails → `adapter.dispatch()` returns Err before any
    // stream. The actor emits NO TurnStart; instead it emits MessageFailed
    // keyed by the returned message_id. The agent remains usable.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    // First turn fails to dispatch; the second (and beyond) streams — proving
    // the actor stays usable after a dispatch failure.
    let factory = TestFactory::sequence(
        [MockScenario::DispatchFails, MockScenario::Streaming],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let send_id = Uuid::now_v7();
    let message_id = accepted(
        dispatcher
            .send_message(
                agent.id,
                "won't dispatch",
                vec![],
                send_id,
                Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
                OnBusy::Enqueue,
            )
            .await,
    );

    within(
        &emitter,
        "message_failed",
        emitter.wait_for_type("message_failed", 1),
    )
    .await;
    // The actor also drains to idle after the failed (un-started) turn.
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    assert_eq!(
        count_type(&events, "turn_start"),
        0,
        "dispatch failure emits no TurnStart"
    );
    let failed = events
        .iter()
        .find(|(_, v)| event_type(v) == "message_failed")
        .expect("a message_failed event");
    assert_eq!(
        extract_message_id(&failed.1),
        message_id,
        "message_failed is keyed by the accepted send's message_id"
    );
    assert_eq!(
        failed.1["send_id"].as_str(),
        Some(send_id.to_string().as_str()),
        "message_failed carries the send_id (so a backend-originated send can attach its failure)"
    );

    // The next send must run to completion — the agent isn't stuck.
    dispatcher
        .send_message(
            agent.id,
            "now works",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start after recovery",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    within(
        &emitter,
        "second agent_idle",
        emitter.wait_for_type("agent_idle", 2),
    )
    .await;
}

#[tokio::test]
async fn agent_idle_is_last_event_and_unblocks_next_send() {
    // (1) AgentIdle is the LAST event on the per-agent channel for a dispatch.
    // (2) A fresh send afterward works (no Busy / no stuck state).
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "first",
            vec![],
            Uuid::now_v7(),
            Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    let last = events.last().expect("at least one event emitted");
    assert_eq!(
        event_type(&last.1),
        "agent_idle",
        "AgentIdle must be the last event on the per-agent channel; got {:?}",
        events
            .iter()
            .map(|(_, v)| event_type(v))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        last.1["agent_id"].as_str().unwrap(),
        agent.id.to_string(),
        "AgentIdle agent_id matches the dispatched agent"
    );
    assert_eq!(
        count_type(&events, "agent_idle"),
        1,
        "exactly one AgentIdle per dispatch"
    );

    // A fresh send to the same agent runs to a second idle.
    dispatcher
        .send_message(
            agent.id,
            "second",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "second agent_idle",
        emitter.wait_for_type("agent_idle", 2),
    )
    .await;
}

#[tokio::test]
async fn agent_idle_is_last_after_codex_post_terminal_enrichment_sequence() {
    // Pins the ordering invariant for Codex's post-terminal enrichment:
    // TurnEnd → RateLimit → SessionMeta → agent_idle, agent_idle strictly last.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::CodexPostTerminalEnrichment,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    let type_sequence: Vec<&str> = events.iter().map(|(_, v)| event_type(v)).collect();
    assert_eq!(
        type_sequence,
        vec![
            "turn_start",
            "content_chunk",
            "turn_end",
            "rate_limit_event",
            "session_meta",
            "agent_idle",
        ],
        "post-terminal events must preserve adapter order, and AgentIdle must come after all of them"
    );
    let last_idx = type_sequence
        .iter()
        .rposition(|t| *t == "agent_idle")
        .unwrap();
    assert_eq!(
        last_idx,
        type_sequence.len() - 1,
        "AgentIdle must be strictly the final event — no trailing events allowed"
    );
}

/// Drive one turn of the given scenario and return the dispatched agent's id
/// alongside the inventory snapshots the injected metadata cache recorded.
async fn inventory_calls_for(scenario: MockScenario) -> (AgentId, Vec<InventoryCall>) {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let factory = TestFactory::sequence_with_metadata(
        [scenario],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );
    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let calls = metadata.inventory_calls.lock().unwrap().clone();
    (agent.id, calls)
}

#[tokio::test]
async fn a_stream_only_inventory_is_persisted_to_the_metadata_cache() {
    // Durability gate: Claude's `system/init` inventory has no session-file
    // equivalent (class C), so it must be cached to survive a restart — and
    // the gate is on the event's `source`, not the harness, which is what
    // keeps the dispatcher harness-agnostic.
    let before = Utc::now();
    let (agent_id, calls) = inventory_calls_for(MockScenario::SessionMetaWithSource(
        SessionMetaSource::StreamOnly,
    ))
    .await;
    let after = Utc::now();

    assert_eq!(
        calls.len(),
        1,
        "a StreamOnly inventory must be persisted exactly once"
    );
    let (recorded_agent, inventory, captured_at) = &calls[0];
    assert_eq!(*recorded_agent, agent_id);
    assert_eq!(
        inventory
            .mcp_servers
            .as_deref()
            .and_then(|s| s.first())
            .map(|s| s.status.as_str()),
        Some("needs-auth"),
        "the snapshot carries the real statuses, which is the point of caching it"
    );
    assert!(
        *captured_at >= before && *captured_at <= after,
        "captured_at must be stamped at record time (roughly now) so the card can age it"
    );
}

#[tokio::test]
async fn a_session_file_backed_inventory_is_not_persisted() {
    // Negative case: Codex's inventory is re-read from its own rollout on
    // every load (class B). A cached copy could only go stale against a file
    // that is already durable.
    let (_, calls) = inventory_calls_for(MockScenario::SessionMetaWithSource(
        SessionMetaSource::SessionFileBacked,
    ))
    .await;
    assert!(
        calls.is_empty(),
        "a SessionFileBacked inventory must NOT be persisted (the harness file is canonical); got {calls:?}"
    );
}

#[tokio::test]
async fn stream_only_rate_limit_is_persisted_to_metadata_cache() {
    // Durability gate: a RateLimitEvent whose source is StreamOnly (class-C,
    // no on-disk equivalent — Claude) must be recorded to the metadata cache
    // so it survives restart.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let before = Utc::now();
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::RateLimitWithSource(
            RateLimitSource::StreamOnly,
        )],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let after = Utc::now();

    let calls = metadata.calls.lock().unwrap();
    assert_eq!(
        calls.len(),
        2,
        "a rate-limit arriving before its model is first persisted generically, then repaired"
    );
    assert_eq!(calls[0].2, None);
    assert!(
        calls[0].3 >= before && calls[0].3 <= after,
        "the reading's capture time is stamped when it arrives (roughly now)"
    );
    let (recorded_agent, payload, model, captured_at) = &calls[1];
    assert_eq!(*recorded_agent, agent.id);
    assert_eq!(payload["primary"]["used_percent"], 42.0);
    assert_eq!(model.as_deref(), Some("mock-fable"));
    // **The repair must not restamp the reading.** It attaches a model label to a
    // measurement already taken, and `captured_at` is what orders one agent's
    // restored reading against another's — so advancing it let a stale reading
    // outrank a sibling agent's fresher one at project open, and told the user it
    // had been measured just now. Same instant, not merely "roughly now": the
    // second write carries the first write's time.
    assert_eq!(
        *captured_at, calls[0].3,
        "a model repair must reuse the reading's own capture time, not take a new one"
    );
}

#[tokio::test]
async fn stream_only_rate_limit_with_known_model_is_persisted_once() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::RateLimitAfterModel],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let calls = metadata.calls.lock().unwrap();
    assert_eq!(
        calls.len(),
        1,
        "a terminal repeating the already-known model must not rewrite the snapshot"
    );
    assert_eq!(calls[0].0, agent.id);
    assert_eq!(calls[0].1["primary"]["used_percent"], 42.0);
    assert_eq!(calls[0].2.as_deref(), Some("mock-fable"));
}

#[tokio::test]
async fn session_file_backed_rate_limit_is_not_persisted() {
    // Durability gate, negative case: a SessionFileBacked rate-limit (class-B,
    // already durable in the harness's own session file — Codex) must NOT be
    // re-persisted to the metadata cache.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::RateLimitWithSource(
            RateLimitSource::SessionFileBacked,
        )],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    // The wire event still reaches the frontend (the reducer overwrites the
    // live value); only Switchboard-side *persistence* is gated.
    assert!(
        emitter
            .snapshot()
            .iter()
            .any(|(_, v)| event_type(v) == "rate_limit_event"),
        "the rate_limit_event must still be emitted on the wire"
    );
    assert!(
        metadata.calls.lock().unwrap().is_empty(),
        "SessionFileBacked rate-limit must NOT be persisted (harness file is canonical)"
    );
}

#[tokio::test]
async fn stream_only_context_window_is_persisted_to_metadata_cache() {
    // Restart-continuity gate: a TurnEnd carrying a StreamOnly context window
    // (class-C — Claude's `result.modelUsage`) must be recorded to the metadata
    // cache so the context bar renders on reopen. Keyed on the running agent.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let before = Utc::now();
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::CompletesWithContextWindow {
            context_window: 200_000,
            context_tokens_after_turn: Some(125),
            stable_message_id: Some("mock-message".to_owned()),
            source: ContextWindowSource::StreamOnly {
                model: "mock-model".to_owned(),
            },
        }],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let after = Utc::now();

    let calls = metadata.context_window_calls.lock().unwrap();
    assert_eq!(
        calls.len(),
        1,
        "a StreamOnly context window must be persisted exactly once"
    );
    let (recorded_agent, context_window, model, message_id, captured_at) = &calls[0];
    assert_eq!(*recorded_agent, agent.id);
    assert_eq!(*context_window, 200_000);
    assert_eq!(model, "mock-model");
    assert_eq!(message_id, "mock-message");
    assert!(
        *captured_at >= before && *captured_at <= after,
        "captured_at must be stamped at record time (roughly now)"
    );
}

#[tokio::test]
async fn a_compactions_window_is_persisted_under_its_boundary_record() {
    // A compaction has no message id, so its window is keyed by the
    // `compact_boundary` record's `uuid` instead, through its own cache call.
    // The message-keyed call must not fire for it: that snapshot belongs to
    // the latest reply, and the compaction would overwrite it.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::CompletesWithContextWindow {
            context_window: 200_000,
            context_tokens_after_turn: Some(16_627),
            stable_message_id: None,
            source: ContextWindowSource::StreamOnlyCompaction {
                model: "mock-model".to_owned(),
                boundary_id: "boundary-uuid".to_owned(),
            },
        }],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let calls = metadata.compaction_window_calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "persisted exactly once");
    let (recorded_agent, context_window, model, boundary_id, _) = &calls[0];
    assert_eq!(*recorded_agent, agent.id);
    assert_eq!(*context_window, 200_000);
    assert_eq!(model, "mock-model");
    assert_eq!(boundary_id, "boundary-uuid");
    assert!(
        metadata.context_window_calls.lock().unwrap().is_empty(),
        "the message-keyed snapshot is the latest reply's, not the compaction's"
    );
}

#[tokio::test]
async fn impossible_stream_only_context_window_is_not_persisted() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::CompletesWithContextWindow {
            context_window: 100,
            context_tokens_after_turn: Some(125),
            stable_message_id: Some("mock-message".to_owned()),
            source: ContextWindowSource::StreamOnly {
                model: "mock-model".to_owned(),
            },
        }],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert!(
        metadata.context_window_calls.lock().unwrap().is_empty(),
        "a window smaller than the parent post-turn occupancy must not be persisted"
    );
}

#[tokio::test]
async fn stream_only_window_without_parent_occupancy_is_not_persisted() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::CompletesWithContextWindow {
            context_window: 200_000,
            context_tokens_after_turn: None,
            stable_message_id: Some("mock-message".to_owned()),
            source: ContextWindowSource::StreamOnly {
                model: "mock-model".to_owned(),
            },
        }],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert!(
        metadata.context_window_calls.lock().unwrap().is_empty(),
        "a window without valid parent occupancy must not be persisted"
    );
}

#[tokio::test]
async fn stream_only_window_without_message_join_key_is_not_persisted() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::CompletesWithContextWindow {
            context_window: 200_000,
            context_tokens_after_turn: Some(125),
            stable_message_id: None,
            source: ContextWindowSource::StreamOnly {
                model: "mock-model".to_owned(),
            },
        }],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert!(
        metadata.context_window_calls.lock().unwrap().is_empty(),
        "a window without its exact assistant-message join key must not be persisted"
    );
}

#[tokio::test]
async fn session_file_backed_context_window_is_not_persisted() {
    // Durability gate, negative case: a SessionFileBacked context window
    // (class-B, already durable in Codex's own session file) must NOT be
    // shadow-cached to the metadata sidecar — mirrors the rate-limit gate.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::CompletesWithContextWindow {
            context_window: 272_000,
            context_tokens_after_turn: Some(125),
            stable_message_id: Some("mock-message".to_owned()),
            source: ContextWindowSource::SessionFileBacked,
        }],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert!(
        metadata.context_window_calls.lock().unwrap().is_empty(),
        "SessionFileBacked context window must NOT be persisted (harness file is canonical)"
    );
}

#[tokio::test]
async fn real_spend_turn_with_message_id_is_persisted_to_metadata_cache() {
    // Restart-continuity gate: a TurnEnd carrying a real-spend `spend` and a
    // join key (`stable_message_id`) must be recorded so the inline cost +
    // overage marker re-attaches on reopen. Keyed on the running agent + the
    // turn's message id.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let before = Utc::now();
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::CompletesWithSpend {
            total_cost_usd: Some(0.0125),
            spend: Some(TurnSpend {
                real_spend: true,
                is_overage: true,
                overage_resets_at: None,
            }),
            stable_message_id: Some("msg_test31".to_owned()),
        }],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let after = Utc::now();

    let calls = metadata.turn_spend_calls.lock().unwrap();
    assert_eq!(
        calls.len(),
        1,
        "a real-spend turn with a message id must be persisted exactly once"
    );
    let (recorded_agent, message_id, cost, spend, captured_at) = &calls[0];
    assert_eq!(*recorded_agent, agent.id);
    assert_eq!(message_id, "msg_test31");
    assert_eq!(*cost, Some(0.0125));
    assert!(spend.is_overage);
    assert!(
        *captured_at >= before && *captured_at <= after,
        "captured_at must be stamped at record time (roughly now)"
    );
}

#[tokio::test]
async fn non_real_spend_turn_is_not_persisted() {
    // Gate, negative case: a TurnEnd whose `spend.real_spend` is false (a
    // normal-quota Claude turn) must NOT be persisted — the cost/overage
    // surface only renders on real-spend turns, so there's nothing durable to
    // re-attach.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::CompletesWithSpend {
            total_cost_usd: Some(0.5),
            spend: Some(TurnSpend {
                real_spend: false,
                is_overage: false,
                overage_resets_at: None,
            }),
            stable_message_id: Some("msg_normal".to_owned()),
        }],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert!(
        metadata.turn_spend_calls.lock().unwrap().is_empty(),
        "a non-real-spend turn must NOT be persisted (nothing renders on reopen)"
    );
}

#[tokio::test]
async fn real_spend_turn_without_message_id_is_not_persisted() {
    // Gate, negative case: without a join key (`stable_message_id`) the record
    // could not be re-attached on reopen, so it must NOT be persisted even
    // though the turn is real-spend. Gates on key presence, not harness.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let metadata = Arc::new(RecordingMetadataCache::default());
    let factory = TestFactory::sequence_with_metadata(
        [MockScenario::CompletesWithSpend {
            total_cost_usd: Some(0.0125),
            spend: Some(TurnSpend {
                real_spend: true,
                is_overage: true,
                overage_resets_at: None,
            }),
            stable_message_id: None,
        }],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::clone(&metadata) as Arc<dyn MetadataCache>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert!(
        metadata.turn_spend_calls.lock().unwrap().is_empty(),
        "a real-spend turn without a join key must NOT be persisted (un-rejoinable)"
    );
}

#[tokio::test]
async fn cancel_in_flight_synthesizes_cancelled_then_idle_and_unblocks_next_send() {
    // The mock adapter parks until the token fires, then ends its stream
    // WITHOUT a terminal — the dispatcher must synthesize TurnEnd { Cancelled }.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    // First turn parks-until-cancel; the second streams — proving the agent is
    // re-promptable after a cancellation.
    let factory = TestFactory::sequence(
        [MockScenario::AwaitCancellation, MockScenario::Streaming],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "long task",
            vec![],
            Uuid::now_v7(),
            Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    // Wait until the turn is actually live before cancelling.
    within(
        &emitter,
        "turn_start (in flight)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    assert_eq!(
        dispatcher.cancel(agent.id, CancelSource::User),
        CancelOutcome::Requested,
        "cancelling an in-flight turn requests cancellation"
    );
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    let types: Vec<&str> = events.iter().map(|(_, v)| event_type(v)).collect();
    assert_eq!(
        types,
        vec!["turn_start", "content_chunk", "turn_end", "agent_idle"],
        "dispatcher synthesizes the cancelled terminal then AgentIdle"
    );
    let terminal = &events[2].1;
    assert_eq!(terminal["outcome"]["status"], "cancelled");
    assert_eq!(
        terminal["outcome"]["source"], "user",
        "the dispatcher stamps the source it was cancelled with"
    );

    // Re-promptable immediately: a fresh send runs to a second idle.
    dispatcher
        .send_message(
            agent.id,
            "next",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "second agent_idle",
        emitter.wait_for_type("agent_idle", 2),
    )
    .await;
}

#[tokio::test]
async fn cancel_when_not_in_flight_emits_no_cancelled_terminal() {
    // Cancel delivered to an idle (but existing) actor is an in-actor no-op: no
    // synthesized Cancelled terminal is emitted. For a truly unknown agent,
    // cancel returns NothingToCancel.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();

    // Unknown agent → no actor exists.
    assert_eq!(
        dispatcher.cancel(agent.id, CancelSource::User),
        CancelOutcome::NothingToCancel,
        "no actor for an agent that was never dispatched to"
    );

    // Run a turn to completion so the actor exists and is idle.
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );
    dispatcher
        .send_message(
            agent.id,
            "hi",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    // Cancel the now-idle actor: delivered (Requested) but a no-op internally.
    dispatcher.cancel(agent.id, CancelSource::User);

    // Behaviorally: no cancelled terminal ever appears, only the one completed.
    let statuses: Vec<String> = emitter
        .snapshot()
        .into_iter()
        .filter(|(_, v)| event_type(v) == "turn_end")
        .map(|(_, v)| v["outcome"]["status"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(statuses, vec!["completed".to_owned()]);
}

#[tokio::test]
async fn cancel_after_terminal_is_a_no_op_and_emits_no_extra_cancelled() {
    // After a turn's terminal, a cancel produces no extra Cancelled event.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "hi",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    dispatcher.cancel(agent.id, CancelSource::User);

    // Exactly one terminal, and it is `completed` — no spurious cancelled.
    let terminal_statuses: Vec<String> = emitter
        .snapshot()
        .into_iter()
        .filter(|(_, v)| event_type(v) == "turn_end")
        .map(|(_, v)| v["outcome"]["status"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(terminal_statuses, vec!["completed".to_owned()]);
}

#[tokio::test]
async fn completed_turn_journals_send_but_no_outcome() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello world",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let turn_id = extract_turn_id(
        &emitter
            .snapshot()
            .iter()
            .find(|(_, v)| event_type(v) == "turn_start")
            .expect("a turn_start")
            .1,
    );
    let sends = journal.sends.lock().unwrap();
    assert_eq!(sends.len(), 1, "the send is journaled at turn-start");
    assert_eq!(sends[0].0, turn_id);
    assert_eq!(sends[0].1, "hello world");
    assert!(
        journal.outcomes.lock().unwrap().is_empty(),
        "a completed turn writes no outcome record — its content lives in the harness file"
    );
}

#[tokio::test]
async fn cancelled_turn_journals_send_and_a_cancelled_outcome() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );

    dispatcher
        .send_message(
            agent.id,
            "long task",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start (in flight)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    dispatcher.cancel(agent.id, CancelSource::Workflow);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let turn_id = extract_turn_id(
        &emitter
            .snapshot()
            .iter()
            .find(|(_, v)| event_type(v) == "turn_start")
            .expect("a turn_start")
            .1,
    );
    assert_eq!(journal.sends.lock().unwrap().len(), 1);
    let outcomes = journal.outcomes.lock().unwrap();
    assert_eq!(
        outcomes.len(),
        1,
        "a cancelled turn writes one outcome record"
    );
    assert_eq!(outcomes[0].0, turn_id);
    assert_eq!(
        outcomes[0].1,
        TurnOutcome::Cancelled {
            source: CancelSource::Workflow
        },
        "the journaled outcome carries the stamped source"
    );
}

/// Records every event, and for each `turn_end` whether the journal already held
/// that turn's outcome when the event arrived.
struct JournalCheckingEmitter {
    inner: Arc<RecordingEmitter>,
    journal: Arc<RecordingJournal>,
    outcome_journaled_at_turn_end: Mutex<Vec<bool>>,
}

impl EventEmitter for JournalCheckingEmitter {
    fn emit(&self, name: &str, payload: serde_json::Value) {
        if event_type(&payload) == "turn_end" {
            let turn_id = extract_turn_id(&payload);
            let journaled = self
                .journal
                .outcomes
                .lock()
                .unwrap()
                .iter()
                .any(|(t, _)| *t == turn_id);
            self.outcome_journaled_at_turn_end
                .lock()
                .unwrap()
                .push(journaled);
        }
        self.inner.emit(name, payload);
    }
}

#[tokio::test]
async fn a_cancelled_turns_outcome_is_journaled_before_its_turn_end_is_emitted() {
    let dispatcher = Arc::new(Dispatcher::new());
    let recording = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    let emitter = Arc::new(JournalCheckingEmitter {
        inner: Arc::clone(&recording),
        journal: Arc::clone(&journal),
        outcome_journaled_at_turn_end: Mutex::new(Vec::new()),
    });
    let agent = agent_record();
    let adapter: Arc<dyn HarnessAdapter> = Arc::new(MockHarnessAdapter::with_scenario(
        MockScenario::AwaitCancellation,
    ));
    let factory = Arc::new(TestFactory {
        refuse_at_start: None,
        hold_preflight: None,
        adapters: Mutex::new(std::collections::VecDeque::from([Arc::clone(&adapter)])),
        last: adapter,
        agent: agent.clone(),
        emitter: Arc::clone(&emitter) as Arc<dyn EventEmitter>,
        journal: Arc::clone(&journal) as Arc<dyn ConversationJournal>,
        metadata: Arc::new(NoopMetadataCache),
        locator_sink: Arc::new(NoopSessionLocatorSink),
    });

    dispatcher
        .send_message(
            agent.id,
            "long task",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &recording,
        "turn_start (in flight)",
        recording.wait_for_type("turn_start", 1),
    )
    .await;
    dispatcher.cancel(agent.id, CancelSource::User);
    within(
        &recording,
        "agent_idle",
        recording.wait_for_type("agent_idle", 1),
    )
    .await;

    assert_eq!(
        *emitter.outcome_journaled_at_turn_end.lock().unwrap(),
        vec![true],
        "a reader that hears the cancelled turn end finds its outcome journaled"
    );
}

#[tokio::test]
async fn failed_turn_journals_send_and_a_failed_outcome() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Fails,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );

    dispatcher
        .send_message(
            agent.id,
            "will fail",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let turn_id = extract_turn_id(
        &emitter
            .snapshot()
            .iter()
            .find(|(_, v)| event_type(v) == "turn_start")
            .expect("a turn_start")
            .1,
    );
    assert_eq!(journal.sends.lock().unwrap().len(), 1);
    let outcomes = journal.outcomes.lock().unwrap();
    assert_eq!(outcomes.len(), 1, "a failed turn writes one outcome record");
    assert_eq!(outcomes[0].0, turn_id);
    assert!(
        matches!(outcomes[0].1, TurnOutcome::Failed { .. }),
        "the journaled outcome is the failure"
    );
}

/// Drives one turn through a keyed terminal and returns the journal so the
/// caller can assert on the recorded send/outcome/link partition.
async fn run_keyed_terminal(scenario: MockScenario) -> (Arc<RecordingJournal>, TurnId) {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    let agent = agent_record();
    let factory = TestFactory::new(
        scenario,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );
    dispatcher
        .send_message(
            agent.id,
            "hi",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let turn_id = extract_turn_id(
        &emitter
            .snapshot()
            .iter()
            .find(|(_, v)| event_type(v) == "turn_start")
            .expect("a turn_start")
            .1,
    );
    (journal, turn_id)
}

#[tokio::test]
async fn completed_turn_with_key_writes_a_link() {
    // A completed turn whose terminal carries a `first_message_id` writes a
    // `TurnLink` for the send↔turn key-join — and no outcome (it completed).
    let (journal, turn_id) = run_keyed_terminal(MockScenario::TerminatesWithKey {
        fail: false,
        first_message_id: Some("msg_first01".to_owned()),
    })
    .await;
    let links = journal.links.lock().unwrap();
    assert_eq!(links.len(), 1, "a keyed completed terminal writes one link");
    assert_eq!(links[0], (turn_id, "msg_first01".to_owned()));
    assert!(
        journal.outcomes.lock().unwrap().is_empty(),
        "a completed turn writes no outcome"
    );
}

#[tokio::test]
async fn failed_turn_with_key_writes_both_link_and_outcome() {
    // A crash-truncated-with-content Failed terminal carries a
    // `first_message_id`: it writes BOTH a link (to correlate the partial
    // on-disk content) AND an outcome (the failed badge). They are complementary.
    let (journal, turn_id) = run_keyed_terminal(MockScenario::TerminatesWithKey {
        fail: true,
        first_message_id: Some("msg_first02".to_owned()),
    })
    .await;
    let links = journal.links.lock().unwrap();
    assert_eq!(
        links.len(),
        1,
        "a keyed failed terminal still writes a link"
    );
    assert_eq!(links[0], (turn_id, "msg_first02".to_owned()));
    let outcomes = journal.outcomes.lock().unwrap();
    assert_eq!(outcomes.len(), 1, "the failed turn also writes its outcome");
    assert!(matches!(outcomes[0].1, TurnOutcome::Failed { .. }));
}

#[tokio::test]
async fn keyless_terminal_writes_no_link() {
    // A terminal with `first_message_id: None` (a non-Claude harness, or a turn
    // that emitted no assistant message) writes no link — it stays on positional.
    let (journal, _turn_id) = run_keyed_terminal(MockScenario::TerminatesWithKey {
        fail: false,
        first_message_id: None,
    })
    .await;
    assert!(
        journal.links.lock().unwrap().is_empty(),
        "no key ⇒ no link (positional correlation)"
    );
}

#[tokio::test]
async fn cancelled_turn_writes_no_link() {
    // A cancel synthesizes a `Cancelled` terminal with no key, so no link — only
    // the cancelled outcome (the real terminal, if any, is latched out).
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );
    dispatcher
        .send_message(
            agent.id,
            "task",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    dispatcher.cancel(agent.id, CancelSource::User);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert!(
        journal.links.lock().unwrap().is_empty(),
        "a cancelled (keyless) terminal writes no link"
    );
    assert_eq!(
        journal.outcomes.lock().unwrap().len(),
        1,
        "only the cancelled outcome is written"
    );
}

#[tokio::test]
async fn mid_turn_identity_writes_the_link_early_and_terminal_does_not_duplicate() {
    // The Claude shape: `TurnIdentity` announces the key mid-stream and the
    // terminal repeats it. The link must be journaled at the identity (so a
    // mid-turn conversation re-read already finds it) and exactly once — the
    // terminal's matching key must not append a second record.
    let (journal, turn_id) = run_keyed_terminal(MockScenario::IdentityThenTerminalWithKey {
        message_id: "msg_early01".to_owned(),
    })
    .await;
    let links = journal.links.lock().unwrap();
    assert_eq!(
        *links,
        vec![(turn_id, "msg_early01".to_owned())],
        "exactly one link, from the mid-turn identity"
    );
    assert!(
        journal.outcomes.lock().unwrap().is_empty(),
        "a completed turn writes no outcome"
    );
}

#[tokio::test]
async fn early_link_write_failure_is_retried_at_the_terminal() {
    // `record_link` is best-effort but reports persistence. An early write
    // that fails must NOT mark the link done — the terminal carries the same
    // key and is the natural retry. Blindly marking it written would forfeit
    // that second chance and lose the link for good.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    // The first record_link call (the early one) fails; the send write is
    // unaffected (separate method).
    *journal.link_failures_remaining.lock().unwrap() = 1;
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::IdentityThenTerminalWithKey {
            message_id: "msg_retry01".to_owned(),
        },
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );
    dispatcher
        .send_message(
            agent.id,
            "hi",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let turn_id = extract_turn_id(
        &emitter
            .snapshot()
            .iter()
            .find(|(_, v)| event_type(v) == "turn_start")
            .expect("a turn_start")
            .1,
    );
    assert_eq!(
        *journal.links.lock().unwrap(),
        vec![(turn_id, "msg_retry01".to_owned())],
        "the terminal retries the failed early write — exactly one persisted link"
    );
}

#[tokio::test]
async fn conflicting_terminal_key_keeps_the_early_link_and_writes_no_second() {
    // Early and terminal keys come from one adapter field, so disagreement is
    // a contract violation. Policy: the persisted early link is authoritative;
    // the terminal writes nothing (two different keys naming one send is not a
    // poison-detectable conflict — a second link would be resolved silently
    // and arbitrarily by claim-once). This pins the single-write behavior;
    // the accompanying tracing::warn is deliberately not asserted here.
    let (journal, turn_id) = run_keyed_terminal(MockScenario::IdentityThenConflictingTerminalKey {
        identity_key: "msg_early02".to_owned(),
        terminal_key: "msg_conflict02".to_owned(),
    })
    .await;
    assert_eq!(
        *journal.links.lock().unwrap(),
        vec![(turn_id, "msg_early02".to_owned())],
        "only the early link persists; the conflicting terminal key is declined"
    );
}

#[tokio::test]
async fn cancelled_turn_with_late_identity_writes_the_link() {
    // The Codex cancel shape: the adapter recovers the turn's durable id from
    // the session file after the kill and emits `TurnIdentity` during the
    // post-cancel drain, before the stream ends. The dispatcher must journal
    // the link from it — the synthesized `Cancelled` terminal never can — so
    // the cancelled turn's on-disk partial content correlates by key instead
    // of permanently depending on the merge's text-matching fallback.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::CancelsWithLateIdentity {
            message_id: "codex-turn-key-01".to_owned(),
        },
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );
    dispatcher
        .send_message(
            agent.id,
            "task",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    dispatcher.cancel(agent.id, CancelSource::User);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let turn_id = extract_turn_id(
        &emitter
            .snapshot()
            .iter()
            .find(|(_, v)| event_type(v) == "turn_start")
            .expect("a turn_start")
            .1,
    );
    assert_eq!(
        *journal.links.lock().unwrap(),
        vec![(turn_id, "codex-turn-key-01".to_owned())],
        "the post-cancel identity journals the cancelled turn's link"
    );
    assert_eq!(
        journal.outcomes.lock().unwrap().len(),
        1,
        "the cancelled outcome is still written"
    );
}

#[tokio::test]
async fn cancellation_latches_and_drops_a_late_real_terminal() {
    // The adapter emits a real `Completed` terminal *after* cancel fires (a
    // buffered result that lost the race). The dispatcher must drop it; the
    // synthesized `Cancelled` wins. Partial content before/after the cancel is
    // still emitted. Exactly one terminal.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::TerminalAfterCancel,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "racing turn",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start (in flight)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    dispatcher.cancel(agent.id, CancelSource::User);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let snapshot = emitter.snapshot();
    let terminal_statuses: Vec<String> = snapshot
        .iter()
        .filter(|(_, v)| event_type(v) == "turn_end")
        .map(|(_, v)| v["outcome"]["status"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        terminal_statuses,
        vec!["cancelled".to_owned()],
        "exactly one terminal, and the late real Completed was dropped in favor of Cancelled"
    );

    // Partial output is preserved past the cancel (system-design §7).
    let chunks: Vec<String> = snapshot
        .iter()
        .filter(|(_, v)| event_type(v) == "content_chunk")
        .map(|(_, v)| v["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        chunks,
        vec!["before-cancel".to_owned(), "after-cancel".to_owned()]
    );

    // Agent-scoped enrichment arriving after the cancel is still forwarded.
    assert!(
        snapshot
            .iter()
            .any(|(_, v)| event_type(v) == "rate_limit_event"),
        "post-cancel agent-scoped enrichment must still be forwarded"
    );
}

#[tokio::test]
async fn send_record_failure_aborts_the_turn_without_starting_it() {
    // Fail-closed: if the user's send can't be journaled, no TurnStart, no
    // adapter dispatch, no outcome marker. Under the actor, the failure surfaces
    // as a MessageFailed event (the async analogue of the old synchronous Err).
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    // FailingJournal errors on record_send, so the turn must not start.
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::new(FailingJournal),
    );

    let message_id = accepted(
        dispatcher
            .send_message(
                agent.id,
                "unpersistable",
                vec![],
                Uuid::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );

    within(
        &emitter,
        "message_failed",
        emitter.wait_for_type("message_failed", 1),
    )
    .await;
    // Actor still drains to idle after the un-started turn.
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    assert_eq!(
        count_type(&events, "turn_start"),
        0,
        "no TurnStart when the send can't be journaled"
    );
    let failed = events
        .iter()
        .find(|(_, v)| event_type(v) == "message_failed")
        .expect("a message_failed event");
    assert_eq!(extract_message_id(&failed.1), message_id);
    assert!(
        failed.1["send_id"].is_null(),
        "a journal-write failure is pre-durable: no send_id, so the live UI invents no row (matches the empty reload)"
    );
}

#[tokio::test]
async fn dispatch_failure_after_send_journals_a_failed_outcome() {
    // The send is journaled before dispatch; if dispatch then fails, a Failed
    // marker is recorded (against the minted turn_id) and a message_failed event
    // appears — no TurnStart.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::DispatchFails,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );

    let message_id = accepted(
        dispatcher
            .send_message(
                agent.id,
                "send then fail to start",
                vec![],
                Uuid::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );

    within(
        &emitter,
        "message_failed",
        emitter.wait_for_type("message_failed", 1),
    )
    .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    assert_eq!(
        count_type(&events, "turn_start"),
        0,
        "no TurnStart on a pre-stream dispatch failure"
    );
    let failed = events
        .iter()
        .find(|(_, v)| event_type(v) == "message_failed")
        .expect("a message_failed event");
    assert_eq!(extract_message_id(&failed.1), message_id);

    assert_eq!(
        journal.sends.lock().unwrap().len(),
        1,
        "the send was journaled before dispatch"
    );
    let outcomes = journal.outcomes.lock().unwrap();
    assert_eq!(
        outcomes.len(),
        1,
        "the dispatch failure is journaled as a Failed marker"
    );
    assert!(matches!(outcomes[0].1, TurnOutcome::Failed { .. }));
}

// ---------------------------------------------------------------------------
// Queueing, removal, teardown, and wire-correlation behaviors.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fifo_multiple_sends_to_busy_agent_dispatch_in_order() {
    // ≥2 sends to a busy agent dispatch in FIFO order: the TurnStart message_ids
    // appear in send order, and the content chunks reflect each prompt in order.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let mut ids: Vec<MessageId> = Vec::new();
    for prompt in ["one", "two", "three"] {
        ids.push(accepted(
            dispatcher
                .send_message(
                    agent.id,
                    prompt,
                    vec![],
                    Uuid::now_v7(),
                    Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
                    OnBusy::Enqueue,
                )
                .await,
        ));
    }

    within(
        &emitter,
        "three turns drained",
        emitter.wait_for(|e| count_type(e, "agent_idle") >= 1 && count_type(e, "turn_start") >= 3),
    )
    .await;

    let events = emitter.snapshot();
    let start_ids: Vec<MessageId> = events
        .iter()
        .filter(|(_, v)| event_type(v) == "turn_start")
        .map(|(_, v)| extract_message_id(v))
        .collect();
    assert_eq!(start_ids, ids, "TurnStart message_ids match send order");

    // The Streaming scenario echoes the prompt as its middle chunk; assert the
    // prompts surface in send order.
    let echoed: Vec<String> = events
        .iter()
        .filter(|(_, v)| event_type(v) == "content_chunk")
        .map(|(_, v)| v["text"].as_str().unwrap().to_owned())
        .filter(|t| ["one", "two", "three"].contains(&t.as_str()))
        .collect();
    assert_eq!(echoed, vec!["one", "two", "three"]);
    assert_eq!(
        count_type(&events, "agent_idle"),
        1,
        "exactly one AgentIdle after the whole chain"
    );
}

/// Helper: after a first turn settles per `first_scenario`, a queued second
/// (Streaming) turn must still auto-dispatch. Covers completed/failed/cancelled
/// first turns. For the cancel case the first turn parks until cancelled, so we
/// must fire the cancel; for completed/failed the first turn settles on its own.
async fn auto_dispatch_after_first(first_scenario: MockScenario, cancel_first: bool) {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    // One per-actor factory: the first turn runs `first_scenario`, the second
    // streams. Both sends are enqueued back-to-back so the second is queued
    // behind the first regardless of how fast the first settles — making the
    // "exactly one idle for the whole chain" assertion deterministic.
    let factory = TestFactory::sequence(
        [first_scenario, MockScenario::Streaming],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "first",
            vec![],
            Uuid::now_v7(),
            Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    let second = accepted(
        dispatcher
            .send_message(
                agent.id,
                "second",
                vec![],
                Uuid::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );

    if cancel_first {
        // The first turn parks until cancelled; fire it once it's live.
        within(
            &emitter,
            "first turn_start",
            emitter.wait_for_type("turn_start", 1),
        )
        .await;
        dispatcher.cancel(agent.id, CancelSource::User);
    }

    // The queued second turn still runs: two turn_starts, one final idle.
    within(
        &emitter,
        "second turn dispatched",
        emitter.wait_for(|e| count_type(e, "turn_start") >= 2 && count_type(e, "agent_idle") >= 1),
    )
    .await;

    let events = emitter.snapshot();
    let last_start = events
        .iter()
        .filter(|(_, v)| event_type(v) == "turn_start")
        .nth(1)
        .expect("a second turn_start");
    assert_eq!(
        extract_message_id(&last_start.1),
        second,
        "the queued second turn auto-dispatched"
    );
    assert_eq!(
        count_type(&events, "agent_idle"),
        1,
        "exactly one AgentIdle after the chain"
    );
}

#[tokio::test]
async fn auto_dispatch_after_completed_first_turn() {
    auto_dispatch_after_first(MockScenario::Streaming, false).await;
}

#[tokio::test]
async fn auto_dispatch_after_failed_first_turn() {
    auto_dispatch_after_first(MockScenario::Fails, false).await;
}

#[tokio::test]
async fn auto_dispatch_after_cancelled_first_turn() {
    auto_dispatch_after_first(MockScenario::AwaitCancellation, true).await;
}

#[tokio::test]
async fn queued_sends_keep_the_selection_captured_at_submission() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let mut agent = agent_record();
    agent.model = Some("opus".to_owned());
    agent.effort = Some("high".to_owned());
    let mut switched_agent = agent.clone();
    switched_agent.model = Some("sonnet".to_owned());
    switched_agent.effort = Some("medium".to_owned());
    let selections = Arc::new(Mutex::new(Vec::new()));
    let first: Arc<dyn HarnessAdapter> = Arc::new(SelectionRecordingAdapter {
        inner: MockHarnessAdapter::with_scenario(MockScenario::AwaitCancellation),
        selections: Arc::clone(&selections),
    });
    let second: Arc<dyn HarnessAdapter> = Arc::new(SelectionRecordingAdapter {
        inner: MockHarnessAdapter::with_scenario(MockScenario::Streaming),
        selections: Arc::clone(&selections),
    });
    let first_factory = TestFactory::with_adapters(
        [first, second],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );
    let switched_factory = TestFactory::with_adapters(
        [
            Arc::new(MockHarnessAdapter::with_scenario(MockScenario::Streaming))
                as Arc<dyn HarnessAdapter>,
        ],
        switched_agent,
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "first",
            vec![],
            Uuid::now_v7(),
            first_factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "first turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    dispatcher
        .send_message(
            agent.id,
            "second",
            vec![],
            Uuid::now_v7(),
            switched_factory,
            OnBusy::Enqueue,
        )
        .await;
    dispatcher.cancel(agent.id, CancelSource::User);
    within(
        &emitter,
        "queued turn dispatched",
        emitter.wait_for(|events| {
            count_type(events, "turn_start") >= 2 && count_type(events, "agent_idle") >= 1
        }),
    )
    .await;

    assert_eq!(
        *selections.lock().unwrap(),
        vec![
            (Some("opus".to_owned()), Some("high".to_owned())),
            (Some("sonnet".to_owned()), Some("medium".to_owned())),
        ]
    );
}

#[tokio::test]
async fn queries_to_an_idle_agent_emit_no_agent_idle() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let first_send = Uuid::now_v7();
    dispatcher
        .send_message(
            agent.id,
            "first",
            vec![],
            first_send,
            Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "first turn settled",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert!(!dispatcher.has_pending_work(agent.id).await);
    assert!(!dispatcher.has_work_for_send(agent.id, first_send).await);
    assert!(dispatcher.accepts_now(agent.id).await);
    assert!(dispatcher.running_turn_kind(agent.id).await.is_none());
    assert!(matches!(
        dispatcher.wait_for_current_turn(agent.id).await,
        CurrentTurnWait::Idle
    ));

    // The actor handles commands in order, so every event a query caused is
    // recorded before the second turn's `agent_idle`.
    dispatcher
        .send_message(
            agent.id,
            "second",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "second turn settled",
        emitter.wait_for(|events| {
            count_type(events, "turn_end") >= 2
                && event_type(&events[events.len() - 1].1) == "agent_idle"
        }),
    )
    .await;

    assert_eq!(
        count_type(&emitter.snapshot(), "agent_idle"),
        2,
        "one agent_idle per turn, none for a query"
    );
}

#[tokio::test]
async fn a_send_queued_behind_a_query_to_an_idle_agent_still_ends_in_agent_idle() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "first",
            vec![],
            Uuid::now_v7(),
            Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "first turn settled",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    // The order is the point: the query wakes the parked actor with the send
    // already behind it. The single poll puts the query in the mailbox, and an
    // `Enqueue` send never yields, so on this one-thread runtime the actor
    // cannot run until the query is awaited.
    let mut query = std::pin::pin!(dispatcher.has_pending_work(agent.id));
    assert!(futures::poll!(query.as_mut()).is_pending());
    dispatcher
        .send_message(
            agent.id,
            "second",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    assert_eq!(
        count_type(&emitter.snapshot(), "turn_start"),
        1,
        "the actor has not run since the query was sent"
    );
    assert!(!query.await, "answered before the send was admitted");

    within(
        &emitter,
        "agent_idle after the second turn",
        emitter.wait_for_type("agent_idle", 2),
    )
    .await;
    let events = emitter.snapshot();
    assert_eq!(count_type(&events, "turn_end"), 2);
    assert_eq!(count_type(&events, "agent_idle"), 2);
    assert_eq!(event_type(&events[events.len() - 1].1), "agent_idle");
}

#[tokio::test]
async fn pending_work_covers_the_running_turn_and_its_queue() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::with_adapters(
        [
            Arc::new(MockHarnessAdapter::with_scenario(
                MockScenario::AwaitCancellation,
            )) as Arc<dyn HarnessAdapter>,
            Arc::new(MockHarnessAdapter::with_scenario(MockScenario::Streaming))
                as Arc<dyn HarnessAdapter>,
        ],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    assert!(!dispatcher.has_pending_work(agent.id).await);
    dispatcher
        .send_message(
            agent.id,
            "running",
            vec![],
            Uuid::now_v7(),
            factory.clone(),
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "first turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    assert!(dispatcher.has_pending_work(agent.id).await);

    dispatcher
        .send_message(
            agent.id,
            "queued",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    assert!(dispatcher.has_pending_work(agent.id).await);

    dispatcher.cancel(agent.id, CancelSource::User);
    within(
        &emitter,
        "queued turn dispatched and settled",
        emitter.wait_for(|events| {
            count_type(events, "turn_start") >= 2 && count_type(events, "agent_idle") >= 1
        }),
    )
    .await;
    assert!(!dispatcher.has_pending_work(agent.id).await);
}

#[tokio::test]
async fn pending_work_is_true_from_the_moment_a_send_returns() {
    // The actor takes commands in order, so a question asked right after the
    // send is answered only once the send's turn is running, never in the
    // instant before it starts.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    accepted(
        dispatcher
            .send_message(
                agent.id,
                "running",
                vec![],
                Uuid::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );
    assert!(dispatcher.has_pending_work(agent.id).await);
    assert!(dispatcher.has_any_pending_work().await);

    dispatcher.cancel(agent.id, CancelSource::User);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert!(!dispatcher.has_pending_work(agent.id).await);
    assert!(!dispatcher.has_any_pending_work().await);
}

#[tokio::test]
async fn pending_work_asked_while_a_turn_starts_answers_once_it_runs() {
    // An update closes work intake between two checks for active work. A turn
    // whose preflight read intake as open before it closed can still start, so
    // the second check must wait for that turn rather than answer "no work"
    // while the actor is inside preflight.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let mut factory = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );
    Arc::get_mut(&mut factory).unwrap().hold_preflight = Some(PreflightHold {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });

    accepted(
        dispatcher
            .send_message(
                agent.id,
                "starting",
                vec![],
                Uuid::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("the actor reaches preflight");

    let asked = {
        let dispatcher = Arc::clone(&dispatcher);
        tokio::spawn(async move {
            (
                dispatcher.has_pending_work(agent.id).await,
                dispatcher.has_any_pending_work().await,
            )
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !asked.is_finished(),
        "the actor answers no question while it starts a turn"
    );

    release.notify_one();
    let (one, any) = tokio::time::timeout(Duration::from_secs(5), asked)
        .await
        .expect("answered once the turn runs")
        .unwrap();
    assert!(one, "has_pending_work counts the turn it waited for");
    assert!(any, "has_any_pending_work counts the turn it waited for");

    dispatcher.cancel(agent.id, CancelSource::User);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
}

#[tokio::test]
async fn any_pending_work_counts_every_agent_and_a_closing_one() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let idle_agent = agent_record();
    let busy_agent = agent_record();
    let hold = Arc::new(tokio::sync::Notify::new());
    assert!(
        !dispatcher.has_any_pending_work().await,
        "no actor, no work"
    );

    accepted(
        dispatcher
            .send_message(
                idle_agent.id,
                "quick",
                vec![],
                Uuid::now_v7(),
                TestFactory::new(
                    MockScenario::Streaming,
                    idle_agent.clone(),
                    Arc::clone(&emitter),
                    noop_journal(),
                ),
                OnBusy::Enqueue,
            )
            .await,
    );
    within(
        &emitter,
        "first agent idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert!(
        !dispatcher.has_any_pending_work().await,
        "an idle actor is no work"
    );

    // A turn that has ended but whose stream stays open keeps the actor
    // draining; shutting it down leaves its slot closing until the stream ends.
    accepted(
        dispatcher
            .send_message(
                busy_agent.id,
                "held",
                vec![],
                Uuid::now_v7(),
                TestFactory::new(
                    MockScenario::CompletesThenHolds(Arc::clone(&hold)),
                    busy_agent.clone(),
                    Arc::clone(&emitter),
                    noop_journal(),
                ),
                OnBusy::Enqueue,
            )
            .await,
    );
    within(&emitter, "turn_end", emitter.wait_for_type("turn_end", 2)).await;
    assert!(dispatcher.has_any_pending_work().await);

    let shutdown = {
        let dispatcher = Arc::clone(&dispatcher);
        tokio::spawn(async move {
            dispatcher
                .shutdown_agent(busy_agent.id, CancelSource::Shutdown)
                .await;
        })
    };
    let mut closing = false;
    for _ in 0..200 {
        if !dispatcher.accepts_now(busy_agent.id).await {
            closing = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(closing, "the shutdown marks the slot closing");
    assert!(
        dispatcher.has_any_pending_work().await,
        "a closing slot counts as work"
    );

    hold.notify_one();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .expect("shutdown finishes once the stream ends")
        .unwrap();
    assert!(!dispatcher.has_any_pending_work().await);
}

#[tokio::test]
async fn work_for_a_send_lasts_through_its_drain_and_not_through_a_compactions() {
    let hold = Arc::new(tokio::sync::Notify::new());
    let start_terminal = Arc::new(tokio::sync::Notify::new());
    let end_stream = Arc::new(tokio::sync::Notify::new());
    let (dispatcher, emitter, _journal, agent, factory) = maintenance_fixture([
        MockScenario::CompletesThenHolds(Arc::clone(&hold)),
        MockScenario::CompactionOnSignals {
            start_terminal: Arc::clone(&start_terminal),
            end_stream: Arc::clone(&end_stream),
            fail: false,
        },
    ]);
    let (send, compaction) = (SendId::now_v7(), SendId::now_v7());

    assert!(!dispatcher.has_work_for_send(agent.id, send).await);
    accepted(
        dispatcher
            .send_message(
                agent.id,
                "hello",
                vec![],
                send,
                Arc::clone(&factory),
                OnBusy::Enqueue,
            )
            .await,
    );
    within(
        &emitter,
        "turn_end (send)",
        emitter.wait_for_type("turn_end", 1),
    )
    .await;
    dispatcher.compact_agent(agent.id, compaction, &factory);
    assert_eq!(
        (
            dispatcher.has_work_for_send(agent.id, send).await,
            dispatcher.has_work_for_send(agent.id, compaction).await,
        ),
        (true, true),
        "the send's turn drains after its end, with the compaction queued behind it"
    );

    hold.notify_one();
    within(
        &emitter,
        "turn_start (compaction)",
        emitter.wait_for_type("turn_start", 2),
    )
    .await;
    start_terminal.notify_one();
    within(
        &emitter,
        "turn_end (compaction)",
        emitter.wait_for_type("turn_end", 2),
    )
    .await;
    assert_eq!(
        (
            dispatcher.has_work_for_send(agent.id, send).await,
            dispatcher.has_work_for_send(agent.id, compaction).await,
            dispatcher.has_pending_work(agent.id).await,
        ),
        (false, true, true),
        "the compaction drains after its end: work, but not the send's"
    );

    end_stream.notify_one();
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert!(!dispatcher.has_work_for_send(agent.id, compaction).await);
}

#[tokio::test]
async fn a_closing_actor_answers_for_the_turn_it_drains_and_not_for_a_finished_send() {
    let start_terminal = Arc::new(tokio::sync::Notify::new());
    let end_stream = Arc::new(tokio::sync::Notify::new());
    let (dispatcher, emitter, _journal, agent, factory) = maintenance_fixture([
        MockScenario::Streaming,
        MockScenario::CompactionOnSignals {
            start_terminal: Arc::clone(&start_terminal),
            end_stream: Arc::clone(&end_stream),
            fail: false,
        },
    ]);
    let (send, compaction) = (SendId::now_v7(), SendId::now_v7());
    accepted(
        dispatcher
            .send_message(
                agent.id,
                "hello",
                vec![],
                send,
                Arc::clone(&factory),
                OnBusy::Enqueue,
            )
            .await,
    );
    within(
        &emitter,
        "agent_idle (send)",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    dispatcher.compact_agent(agent.id, compaction, &factory);
    within(
        &emitter,
        "turn_start (compaction)",
        emitter.wait_for_type("turn_start", 2),
    )
    .await;
    start_terminal.notify_one();
    within(
        &emitter,
        "turn_end (compaction)",
        emitter.wait_for_type("turn_end", 2),
    )
    .await;
    assert!(dispatcher.accepts_now(agent.id).await, "not yet closing");

    // The removal's first poll takes the slot and tells the actor to shut
    // down; the actor then drains the compaction, whose stream stays open.
    let mut removal =
        std::pin::pin!(dispatcher.remove_agent(agent.id, CancelSource::Shutdown, || (true, ())));
    assert!(futures::poll!(removal.as_mut()).is_pending());
    assert!(!dispatcher.accepts_now(agent.id).await, "closing");
    assert_eq!(
        (
            dispatcher.has_work_for_send(agent.id, send).await,
            dispatcher.has_work_for_send(agent.id, compaction).await,
        ),
        (false, true),
        "the finished send has no work; the compaction the teardown drains does"
    );

    end_stream.notify_one();
    removal.await;
    assert_eq!(
        (
            dispatcher.has_work_for_send(agent.id, send).await,
            dispatcher.has_work_for_send(agent.id, compaction).await,
        ),
        (false, false),
        "a removed agent owns no work"
    );
}

#[tokio::test]
async fn remove_queued_message_prevents_dispatch_and_returns_payload() {
    // Enqueue behind a busy (AwaitCancellation) turn, remove the queued one →
    // it never dispatches; the removal returns its payload.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let blocker = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "blocker",
            vec![],
            Uuid::now_v7(),
            blocker,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "blocker turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let queued_send_id = Uuid::now_v7();
    let queued = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );
    let queued_id = accepted(
        dispatcher
            .send_message(
                agent.id,
                "queued",
                vec![],
                queued_send_id,
                queued,
                OnBusy::Enqueue,
            )
            .await,
    );

    let removed = dispatcher
        .remove_queued_message(agent.id, queued_id)
        .await
        .expect("the queued message is removable");
    assert_eq!(removed.agent_id, agent.id);
    assert_eq!(removed.send_id, queued_send_id);
    assert_eq!(removed.prompt, "queued");

    // Removing it again (now unknown) → NotQueued.
    assert!(matches!(
        dispatcher.remove_queued_message(agent.id, queued_id).await,
        Err(RemoveQueuedMessageError::NotQueued)
    ));

    // Let the blocker finish; only the blocker's turn ever started.
    dispatcher.cancel(agent.id, CancelSource::User);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert_eq!(
        count_type(&emitter.snapshot(), "turn_start"),
        1,
        "the removed message never dispatched"
    );
}

#[tokio::test]
async fn remove_queued_message_for_unknown_agent_is_not_queued() {
    let dispatcher = Arc::new(Dispatcher::new());
    let agent = agent_record();
    assert!(matches!(
        dispatcher
            .remove_queued_message(agent.id, Uuid::now_v7())
            .await,
        Err(RemoveQueuedMessageError::NotQueued)
    ));
}

#[tokio::test]
async fn cancelling_in_flight_turn_leaves_backlog_intact() {
    // Cancelling the in-flight turn does not drop a queued message — it still
    // dispatches after the cancel.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    // First (running) turn parks until cancelled; the queued second streams.
    let factory = TestFactory::sequence(
        [MockScenario::AwaitCancellation, MockScenario::Streaming],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "running",
            vec![],
            Uuid::now_v7(),
            Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "running turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let queued_id = accepted(
        dispatcher
            .send_message(
                agent.id,
                "queued",
                vec![],
                Uuid::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );

    dispatcher.cancel(agent.id, CancelSource::User);

    // The queued message dispatches after the cancel — two turn_starts, idle.
    within(
        &emitter,
        "queued dispatched after cancel",
        emitter.wait_for(|e| count_type(e, "turn_start") >= 2 && count_type(e, "agent_idle") >= 1),
    )
    .await;

    let events = emitter.snapshot();
    let second_start = events
        .iter()
        .filter(|(_, v)| event_type(v) == "turn_start")
        .nth(1)
        .expect("a second turn_start");
    assert_eq!(extract_message_id(&second_start.1), queued_id);
    // The first turn's terminal is cancelled; the second completes.
    let statuses: Vec<String> = events
        .iter()
        .filter(|(_, v)| event_type(v) == "turn_end")
        .map(|(_, v)| v["outcome"]["status"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        statuses,
        vec!["cancelled".to_owned(), "completed".to_owned()]
    );
}

#[tokio::test]
async fn cancel_fires_token_mid_turn_without_waiting_for_natural_finish() {
    // AwaitCancellation parks forever until its token fires; cancel must fire
    // the token so the turn ends promptly (within the timeout) rather than
    // hanging. Reaching agent_idle at all proves the token was honored.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "parks forever",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    dispatcher.cancel(agent.id, CancelSource::User);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let statuses: Vec<String> = emitter
        .snapshot()
        .into_iter()
        .filter(|(_, v)| event_type(v) == "turn_end")
        .map(|(_, v)| v["outcome"]["status"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(statuses, vec!["cancelled".to_owned()]);
}

#[tokio::test]
async fn shutdown_agent_abandons_queued_message() {
    // With a queued message behind a running (AwaitCancellation) turn,
    // shutdown_agent returns and the queued message is NEVER dispatched.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let running = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "running",
            vec![],
            Uuid::now_v7(),
            running,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "running turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let queued = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );
    dispatcher
        .send_message(
            agent.id,
            "queued",
            vec![],
            Uuid::now_v7(),
            queued,
            OnBusy::Enqueue,
        )
        .await;

    // shutdown_agent returns once the actor has fully stopped.
    tokio::time::timeout(
        WAIT,
        dispatcher.shutdown_agent(agent.id, CancelSource::Shutdown),
    )
    .await
    .expect("shutdown_agent returns within the timeout");

    // The queued message never dispatched: only the running turn ever started.
    assert_eq!(
        count_type(&emitter.snapshot(), "turn_start"),
        1,
        "the backlog was abandoned on shutdown — no second TurnStart"
    );
}

#[tokio::test]
async fn send_racing_shutdown_is_not_resurrected() {
    // The dispatcher's teardown is resurrection-atomic: a send racing
    // `shutdown_agent` must NOT spawn a fresh actor that drives the same harness
    // session concurrently with the draining turn. Whether the racing send lands
    // just before the `Closing` mark (enqueued onto the old actor, then abandoned
    // on shutdown) or just after (rejected outright), the deterministic invariant
    // is the same: **no second `TurnStart` ever appears** — only the original
    // running turn started, and it ends cancelled.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let running = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "running",
            vec![],
            Uuid::now_v7(),
            running,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "running turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    // Race a fresh send against shutdown. A `Streaming` racer would, if it ever
    // started, produce a second turn_start — so its absence proves no resurrection.
    let racer = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );
    let shutdown = dispatcher.shutdown_agent(agent.id, CancelSource::Shutdown);
    let send = dispatcher.send_message(
        agent.id,
        "racer",
        vec![],
        Uuid::now_v7(),
        racer,
        OnBusy::Enqueue,
    );
    let ((), _) = tokio::join!(
        async {
            tokio::time::timeout(WAIT, shutdown)
                .await
                .expect("shutdown converges");
        },
        send,
    );

    // Settle on the original turn's cancelled terminal.
    within(
        &emitter,
        "cancelled terminal",
        emitter.wait_for(|e| {
            e.iter()
                .any(|(_, v)| event_type(v) == "turn_end" && v["outcome"]["status"] == "cancelled")
        }),
    )
    .await;

    let snapshot = emitter.snapshot();
    assert_eq!(
        count_type(&snapshot, "turn_start"),
        1,
        "no fresh turn started during teardown — the racing send was rejected/abandoned, not resurrected"
    );
    assert_eq!(
        snapshot
            .iter()
            .filter(|(_, v)| event_type(v) == "turn_end" && v["outcome"]["status"] == "cancelled")
            .count(),
        1,
        "exactly one cancelled terminal — the original running turn"
    );
}

#[tokio::test]
async fn exactly_one_agent_idle_for_a_two_deep_queue() {
    // With a 2-deep queue, exactly ONE agent_idle (after the last turn); between
    // turns only TurnEnd → TurnStart, no interleaved agent_idle.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    for prompt in ["one", "two"] {
        dispatcher
            .send_message(
                agent.id,
                prompt,
                vec![],
                Uuid::now_v7(),
                Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
                OnBusy::Enqueue,
            )
            .await;
    }

    within(
        &emitter,
        "both turns drained",
        emitter.wait_for(|e| count_type(e, "turn_end") >= 2 && count_type(e, "agent_idle") >= 1),
    )
    .await;

    let events = emitter.snapshot();
    assert_eq!(
        count_type(&events, "agent_idle"),
        1,
        "exactly one AgentIdle for the whole 2-deep chain"
    );
    // agent_idle is the very last event; no idle appears between the two turns.
    let types: Vec<&str> = events.iter().map(|(_, v)| event_type(v)).collect();
    assert_eq!(types.last().copied(), Some("agent_idle"));
    let first_turn_end = types.iter().position(|t| *t == "turn_end").unwrap();
    assert!(
        !types[..first_turn_end].contains(&"agent_idle"),
        "no agent_idle before the first turn ends"
    );
    // After the first turn_end, the next non-content event is a turn_start (not
    // an interleaved idle).
    assert!(
        types[first_turn_end + 1..].contains(&"turn_start"),
        "the second turn starts after the first ends"
    );
}

#[tokio::test]
async fn send_message_id_equals_correlated_turn_start_message_id() {
    // Wire contract: the message_id returned by send_message equals the
    // message_id on the correlated TurnStart.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let message_id = accepted(
        dispatcher
            .send_message(
                agent.id,
                "hello",
                vec![],
                Uuid::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let start = emitter
        .snapshot()
        .into_iter()
        .find(|(_, v)| event_type(v) == "turn_start")
        .expect("a turn_start");
    assert_eq!(extract_message_id(&start.1), message_id);
}

#[tokio::test]
async fn mid_turn_enqueue_chains_without_interleaved_agent_idle() {
    // Enqueue the second message *after* the first turn is already running (not
    // up front), then end the first turn — the second must chain straight on
    // with NO `AgentIdle` flickering out between them. This exercises the
    // mid-turn-enqueue + post-turn command-drain path that the up-front-queue
    // test (`exactly_one_agent_idle_for_a_two_deep_queue`) does not: the "no idle
    // between chained turns" contract must hold structurally, not by timing luck.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    // One per-actor factory handing back AwaitCancellation (turn 1, parks) then
    // Streaming (turn 2, completes).
    let factory = TestFactory::sequence(
        [MockScenario::AwaitCancellation, MockScenario::Streaming],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "first",
            vec![],
            Uuid::now_v7(),
            Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "first turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    // Second send arrives mid-first-turn → enqueued behind the running turn.
    dispatcher
        .send_message(
            agent.id,
            "second",
            vec![],
            Uuid::now_v7(),
            Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    // End the first turn; the second must chain on.
    dispatcher.cancel(agent.id, CancelSource::User);

    within(
        &emitter,
        "both turns started + idle",
        emitter.wait_for(|e| count_type(e, "turn_start") >= 2 && count_type(e, "agent_idle") >= 1),
    )
    .await;

    let events = emitter.snapshot();
    let types: Vec<&str> = events.iter().map(|(_, v)| event_type(v)).collect();
    assert_eq!(
        count_type(&events, "agent_idle"),
        1,
        "exactly one AgentIdle for the whole chain — none flickered between the two turns"
    );
    assert_eq!(
        types.last().copied(),
        Some("agent_idle"),
        "AgentIdle is the final event"
    );
    let idle_pos = types.iter().position(|t| *t == "agent_idle").unwrap();
    assert_eq!(
        types[..idle_pos]
            .iter()
            .filter(|t| **t == "turn_start")
            .count(),
        2,
        "both turns started before the single AgentIdle (chained, not idled-then-redispatched)"
    );
}

#[tokio::test]
async fn cancel_after_completed_turn_writes_no_cancelled_outcome() {
    // Partition integrity (the reason the `select!` tie-break is "an
    // already-observed terminal beats a later cancel", not the reverse): a
    // completed turn's content lives in the harness session file, so the journal
    // must hold NO outcome marker for it. A cancel arriving after the turn
    // already completed is a no-op and must not synthesize a Cancelled terminal
    // or write a Cancelled marker — doing so would double-source the same turn on
    // reload (harness file + journal marker).
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle (turn fully completed)",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    // The turn completed and the agent is idle — this cancel is post-terminal.
    dispatcher.cancel(agent.id, CancelSource::User);
    // Give the no-op cancel a chance to (wrongly) produce a terminal if the guard
    // were broken: wait until the actor has processed it (a second, benign idle).
    within(
        &emitter,
        "post-cancel settle",
        emitter.wait_for(|e| count_type(e, "agent_idle") >= 2),
    )
    .await;

    let events = emitter.snapshot();
    assert!(
        !events
            .iter()
            .any(|(_, v)| event_type(v) == "turn_end" && v["outcome"]["status"] == "cancelled"),
        "no synthesized Cancelled for an already-completed turn"
    );
    assert!(
        journal.outcomes.lock().unwrap().is_empty(),
        "a completed turn writes no outcome marker — even after a post-terminal cancel — so the journal never double-sources a turn whose content is in the harness file"
    );
    assert_eq!(
        journal.sends.lock().unwrap().len(),
        1,
        "the send was journaled at turn-start"
    );
}

// ── cancel_send (send-scoped cancellation across a fan-out's recipients) ──────
//
// A fan-out is N independent turns sharing one `send_id` (one per recipient
// agent). `cancel_send` must stop exactly that send's turns — cancelling an
// in-flight turn iff its `send_id` matches and dropping a still-queued item of
// the send — while never touching a recipient's *later, unrelated* turn (the
// TOCTOU a naive frontend per-agent `cancel_turn` loop would hit).

/// Sources of every synthesized `Cancelled` terminal recorded on an emitter.
fn cancelled_sources(emitter: &RecordingEmitter) -> Vec<String> {
    emitter
        .snapshot()
        .iter()
        .filter(|(_, v)| event_type(v) == "turn_end" && v["outcome"]["status"] == "cancelled")
        .map(|(_, v)| v["outcome"]["source"].as_str().unwrap_or("?").to_owned())
        .collect()
}

#[tokio::test]
async fn cancel_send_cancels_every_in_flight_turn_of_the_send() {
    // Two recipients, both in-flight on the same send. cancel_send stops both.
    let dispatcher = Arc::new(Dispatcher::new());
    let agent_a = agent_record();
    let agent_b = agent_record();
    let emitter_a = Arc::new(RecordingEmitter::new());
    let emitter_b = Arc::new(RecordingEmitter::new());
    let factory_a = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent_a.clone(),
        Arc::clone(&emitter_a),
        noop_journal(),
    );
    let factory_b = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent_b.clone(),
        Arc::clone(&emitter_b),
        noop_journal(),
    );

    let send_id = Uuid::now_v7();
    dispatcher
        .send_message(
            agent_a.id,
            "to A and B",
            vec![],
            send_id,
            factory_a as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    dispatcher
        .send_message(
            agent_b.id,
            "to A and B",
            vec![],
            send_id,
            factory_b as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter_a,
        "A turn_start",
        emitter_a.wait_for_type("turn_start", 1),
    )
    .await;
    within(
        &emitter_b,
        "B turn_start",
        emitter_b.wait_for_type("turn_start", 1),
    )
    .await;

    dispatcher.cancel_send(send_id, &[agent_a.id, agent_b.id], CancelSource::User);

    within(
        &emitter_a,
        "A agent_idle",
        emitter_a.wait_for_type("agent_idle", 1),
    )
    .await;
    within(
        &emitter_b,
        "B agent_idle",
        emitter_b.wait_for_type("agent_idle", 1),
    )
    .await;
    assert_eq!(
        cancelled_sources(&emitter_a),
        vec!["user"],
        "A's turn is cancelled by the user-sourced cancel_send"
    );
    assert_eq!(
        cancelled_sources(&emitter_b),
        vec!["user"],
        "B's turn is cancelled by the same cancel_send"
    );
}

#[tokio::test]
async fn cancel_send_is_scoped_and_spares_a_later_unrelated_turn() {
    // The scoping guard. Recipient A finishes the send's turn and starts a
    // LATER, unrelated turn (different send_id); recipient B is still on the
    // send. cancel_send(send_id) must cancel only B — A's later turn untouched.
    let dispatcher = Arc::new(Dispatcher::new());
    let agent_a = agent_record();
    let agent_b = agent_record();
    let emitter_a = Arc::new(RecordingEmitter::new());
    let emitter_b = Arc::new(RecordingEmitter::new());
    // A: first turn streams to completion, second turn parks (in-flight).
    let factory_a = TestFactory::sequence(
        [MockScenario::Streaming, MockScenario::AwaitCancellation],
        agent_a.clone(),
        Arc::clone(&emitter_a),
        noop_journal(),
    );
    let factory_b = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent_b.clone(),
        Arc::clone(&emitter_b),
        noop_journal(),
    );

    let send_id = Uuid::now_v7();
    let later_send_id = Uuid::now_v7();

    // A's turn on the send completes.
    dispatcher
        .send_message(
            agent_a.id,
            "the send",
            vec![],
            send_id,
            factory_a.clone() as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter_a,
        "A first idle",
        emitter_a.wait_for_type("agent_idle", 1),
    )
    .await;
    // A starts a later, unrelated turn (different send), now in-flight.
    dispatcher
        .send_message(
            agent_a.id,
            "unrelated follow-up",
            vec![],
            later_send_id,
            factory_a as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter_a,
        "A second turn_start",
        emitter_a.wait_for_type("turn_start", 2),
    )
    .await;
    // B is still on the send, in-flight.
    dispatcher
        .send_message(
            agent_b.id,
            "the send",
            vec![],
            send_id,
            factory_b as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter_b,
        "B turn_start",
        emitter_b.wait_for_type("turn_start", 1),
    )
    .await;

    dispatcher.cancel_send(send_id, &[agent_a.id, agent_b.id], CancelSource::User);

    within(
        &emitter_b,
        "B agent_idle",
        emitter_b.wait_for_type("agent_idle", 1),
    )
    .await;
    assert_eq!(
        cancelled_sources(&emitter_b),
        vec!["user"],
        "B (still on the send) is cancelled"
    );

    // Prove A's later turn was spared *deterministically* via the cancel
    // source. `cancel_send` uses `User`; the direct cancel below uses
    // `Shutdown`. A's later turn can only be cancelled once, so its single
    // cancelled terminal's source tells us who cancelled it: if the scoping
    // guard were broken, `cancel_send` (User) would have won and the source
    // would read "user". A correct guard means only the direct `Shutdown`
    // cancel reaches it. This avoids the timing gap of checking
    // `is_empty()` before A's `CancelSend` was even processed.
    dispatcher.cancel(agent_a.id, CancelSource::Shutdown);
    within(
        &emitter_a,
        "A second idle",
        emitter_a.wait_for_type("agent_idle", 2),
    )
    .await;
    assert_eq!(
        cancelled_sources(&emitter_a),
        vec!["shutdown"],
        "A's later turn was cancelled only by the direct Shutdown cancel — \
         cancel_send (User) for the earlier send did not touch it"
    );
}

#[tokio::test]
async fn cancel_send_cancels_in_flight_and_removes_a_queued_recipient_of_the_send() {
    // Recipient X is in-flight on the send; recipient Y is busy on an unrelated
    // turn with the send's message QUEUED behind it. cancel_send cancels X and
    // removes Y's queued item — which therefore never dispatches — without
    // touching Y's unrelated in-flight turn.
    let dispatcher = Arc::new(Dispatcher::new());
    let agent_x = agent_record();
    let agent_y = agent_record();
    let emitter_x = Arc::new(RecordingEmitter::new());
    let emitter_y = Arc::new(RecordingEmitter::new());
    let factory_x = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent_x.clone(),
        Arc::clone(&emitter_x),
        noop_journal(),
    );
    // Y: first (unrelated) turn parks; if the queued send item ever dispatched
    // it would stream — proving via its ABSENCE that removal worked.
    let factory_y = TestFactory::sequence(
        [MockScenario::AwaitCancellation, MockScenario::Streaming],
        agent_y.clone(),
        Arc::clone(&emitter_y),
        noop_journal(),
    );

    let send_id = Uuid::now_v7();
    let unrelated_send_id = Uuid::now_v7();

    // Y is busy on an unrelated turn.
    dispatcher
        .send_message(
            agent_y.id,
            "Y unrelated",
            vec![],
            unrelated_send_id,
            factory_y as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter_y,
        "Y turn_start",
        emitter_y.wait_for_type("turn_start", 1),
    )
    .await;
    // The fan-out: X in-flight, Y enqueued behind its unrelated turn.
    dispatcher
        .send_message(
            agent_y.id,
            "the send",
            vec![],
            send_id,
            // Factory ignored — Y's actor already exists and owns its builder.
            TestFactory::new(
                MockScenario::Streaming,
                agent_y.clone(),
                Arc::clone(&emitter_y),
                noop_journal(),
            ) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    dispatcher
        .send_message(
            agent_x.id,
            "the send",
            vec![],
            send_id,
            factory_x as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter_x,
        "X turn_start",
        emitter_x.wait_for_type("turn_start", 1),
    )
    .await;

    dispatcher.cancel_send(send_id, &[agent_x.id, agent_y.id], CancelSource::User);

    within(
        &emitter_x,
        "X agent_idle",
        emitter_x.wait_for_type("agent_idle", 1),
    )
    .await;
    assert_eq!(
        cancelled_sources(&emitter_x),
        vec!["user"],
        "X's in-flight turn on the send is cancelled"
    );

    // Free Y's unrelated turn; with the queued send item removed, Y goes idle
    // WITHOUT ever dispatching it.
    dispatcher.cancel(agent_y.id, CancelSource::User);
    within(
        &emitter_y,
        "Y agent_idle",
        emitter_y.wait_for_type("agent_idle", 1),
    )
    .await;
    assert_eq!(
        count_type(&emitter_y.snapshot(), "turn_start"),
        1,
        "Y's queued send item was removed and never dispatched (only its unrelated turn started)"
    );
}

#[tokio::test]
async fn cancel_send_for_a_completed_send_is_a_noop() {
    // Every turn of the send already finished. cancel_send is a no-op — no new
    // cancelled terminal, no extra events.
    let dispatcher = Arc::new(Dispatcher::new());
    let agent = agent_record();
    let emitter = Arc::new(RecordingEmitter::new());
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let send_id = Uuid::now_v7();
    dispatcher
        .send_message(agent.id, "quick", vec![], send_id, factory, OnBusy::Enqueue)
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    dispatcher.cancel_send(send_id, &[agent.id], CancelSource::User);

    // Deterministic drain instead of a wall-clock sleep: dispatch a fresh turn.
    // The actor processes commands in order, so by the time this second turn
    // starts it has already processed (and no-op'd) the CancelSend — any
    // erroneous re-cancel would have fired before this turn_start.
    dispatcher
        .send_message(
            agent.id,
            "next",
            vec![],
            Uuid::now_v7(),
            TestFactory::new(
                MockScenario::Streaming,
                agent.clone(),
                Arc::clone(&emitter),
                noop_journal(),
            ),
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "second turn_start",
        emitter.wait_for_type("turn_start", 2),
    )
    .await;

    assert!(
        cancelled_sources(&emitter).is_empty(),
        "cancel_send on a fully-completed send produces no cancelled terminal"
    );
}

#[tokio::test]
async fn cancel_agent_cancels_in_flight_clears_backlog_and_stays_alive() {
    // "Stop agent": one in-flight turn + one queued behind it. cancel_agent
    // cancels the running turn AND drops the queued item (so it never
    // dispatches), but the actor survives — a later send dispatches normally.
    let dispatcher = Arc::new(Dispatcher::new());
    let agent = agent_record();
    let emitter = Arc::new(RecordingEmitter::new());
    // Turn 1 parks until cancelled; turn 2 (the queued one) would Stream if it
    // ever dispatched — its ABSENCE proves the backlog was cleared. Turn 3 (the
    // later send) streams to prove the actor is still alive.
    let factory = TestFactory::sequence(
        [MockScenario::AwaitCancellation, MockScenario::Streaming],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    // Turn 1 in-flight.
    dispatcher
        .send_message(
            agent.id,
            "first",
            vec![],
            Uuid::now_v7(),
            factory as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn 1 start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    // Turn 2 queued behind it (distinct send).
    let queued_send_id = Uuid::now_v7();
    dispatcher
        .send_message(
            agent.id,
            "queued",
            vec![],
            queued_send_id,
            TestFactory::new(
                MockScenario::Streaming,
                agent.clone(),
                Arc::clone(&emitter),
                noop_journal(),
            ) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;

    dispatcher.cancel_agent(agent.id, CancelSource::User);

    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert_eq!(
        cancelled_sources(&emitter),
        vec!["user"],
        "the in-flight turn is cancelled by cancel_agent"
    );
    assert_eq!(
        count_type(&emitter.snapshot(), "turn_start"),
        1,
        "the queued turn was dropped and never dispatched"
    );
    assert_eq!(
        count_type(&emitter.snapshot(), "message_cancelled"),
        1,
        "the dropped queued send emits MessageCancelled so the UI renders it (not the running turn, which gets a Cancelled terminal)"
    );
    let cancelled = emitter
        .snapshot()
        .into_iter()
        .find(|(_, value)| event_type(value) == "message_cancelled")
        .expect("the queued send emits MessageCancelled");
    assert_eq!(
        cancelled.1["send_id"],
        queued_send_id.to_string(),
        "MessageCancelled carries authoritative send correlation"
    );

    // The actor is still alive: a fresh send dispatches normally.
    dispatcher
        .send_message(
            agent.id,
            "after stop",
            vec![],
            Uuid::now_v7(),
            TestFactory::new(
                MockScenario::Streaming,
                agent.clone(),
                Arc::clone(&emitter),
                noop_journal(),
            ) as Arc<dyn DispatchContextFactory>,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "post-stop turn start",
        emitter.wait_for_type("turn_start", 2),
    )
    .await;
}

#[tokio::test]
async fn captured_locator_is_persisted_and_turn_completes() {
    // A SessionLocatorCaptured event (Codex/Antigravity learning its locator at
    // runtime) is persisted via the injected sink and is NOT forwarded to the
    // frontend; the turn completes normally.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let locator = SessionLocator::Uuid(Uuid::now_v7());
    let sink = Arc::new(RecordingLocatorSink::default());
    let factory = TestFactory::sequence_with_locator_sink(
        [MockScenario::CapturesLocator(locator.clone())],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::new(NoopMetadataCache),
        Arc::clone(&sink) as Arc<dyn SessionLocatorSink>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let persisted = sink.persisted.lock().unwrap();
    assert_eq!(
        persisted.len(),
        1,
        "the sink is invoked once per capture event"
    );
    assert_eq!(persisted[0], (agent.id, locator));

    let snapshot = emitter.snapshot();
    // The turn completed...
    assert!(
        snapshot
            .iter()
            .any(|(_, v)| event_type(v) == "turn_end" && v["outcome"]["status"] == "completed"),
        "turn completes after a successful capture"
    );
    // ...and the internal capture event never reached the wire.
    assert!(
        !snapshot
            .iter()
            .any(|(_, v)| event_type(v) == "session_locator_captured"),
        "the capture event must not be forwarded to the frontend"
    );
}

#[tokio::test]
async fn codex_variant_capture_flows_through_the_same_sink() {
    // The capture path is locator-variant-agnostic: a `Codex` locator persists
    // through the same dispatcher event + sink as the `Uuid` (Antigravity) one,
    // with no `match harness` anywhere in the dispatcher.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let locator = SessionLocator::Codex {
        thread_id: "thread-abc".to_owned(),
        partition_date: chrono::NaiveDate::from_ymd_opt(2026, 5, 16).unwrap(),
    };
    let sink = Arc::new(RecordingLocatorSink::default());
    let factory = TestFactory::sequence_with_locator_sink(
        [MockScenario::CapturesLocator(locator.clone())],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::new(NoopMetadataCache),
        Arc::clone(&sink) as Arc<dyn SessionLocatorSink>,
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let persisted = sink.persisted.lock().unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0], (agent.id, locator));
}

#[tokio::test]
async fn capture_persist_failure_fails_the_turn() {
    // The load-bearing distinction from MetadataCache: a persist failure on
    // capture fails the turn (a lost locator silently starts a fresh session
    // next turn), rather than being swallowed.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::sequence_with_locator_sink(
        [MockScenario::CapturesLocator(SessionLocator::Uuid(
            Uuid::now_v7(),
        ))],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::new(NoopMetadataCache),
        Arc::new(FailingLocatorSink),
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let snapshot = emitter.snapshot();
    let terminal = snapshot
        .iter()
        .find(|(_, v)| event_type(v) == "turn_end")
        .expect("a turn_end terminal");
    assert_eq!(
        terminal.1["outcome"]["status"], "failed",
        "a capture-persist failure fails the turn"
    );
    assert_eq!(terminal.1["outcome"]["kind"], "adapter_failure");
    assert!(
        !snapshot
            .iter()
            .any(|(_, v)| event_type(v) == "turn_end" && v["outcome"]["status"] == "completed"),
        "the turn must not also complete"
    );
}

#[tokio::test]
async fn capture_persist_failure_suppresses_subsequent_stream_events() {
    // After a force-failed turn, the adapter may keep emitting (Antigravity's
    // post-exit drain emits content + terminal after the capture). None of it
    // may reach the wire — the turn is authoritatively over, and a "failed"
    // terminal followed by more content would corrupt the lifecycle contract.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::sequence_with_locator_sink(
        // capture FIRST, then content + a completed terminal.
        [MockScenario::CapturesLocatorThenContent(
            SessionLocator::Uuid(Uuid::now_v7()),
        )],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::new(NoopMetadataCache),
        Arc::new(FailingLocatorSink),
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let snapshot = emitter.snapshot();
    // Exactly one terminal, and it's the synthesized failure.
    let terminals: Vec<_> = snapshot
        .iter()
        .filter(|(_, v)| event_type(v) == "turn_end")
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one terminal");
    assert_eq!(terminals[0].1["outcome"]["status"], "failed");
    // No post-capture content leaked past the failed terminal.
    assert!(
        !snapshot
            .iter()
            .any(|(_, v)| event_type(v) == "content_chunk"),
        "content emitted after the capture must be suppressed on a force-failed turn"
    );
}

#[tokio::test]
async fn repeated_capture_events_each_persist_and_are_not_deduped() {
    // The fork-and-heal shape at the dispatcher layer: a capture event on a
    // second turn re-invokes the sink — the dispatcher never suppresses a
    // capture as a duplicate (else a healed locator would be dropped).
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let sink = Arc::new(RecordingLocatorSink::default());
    let factory = TestFactory::sequence_with_locator_sink(
        [
            MockScenario::CapturesLocator(SessionLocator::Uuid(Uuid::now_v7())),
            MockScenario::CapturesLocator(SessionLocator::Uuid(Uuid::now_v7())),
        ],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::new(NoopMetadataCache),
        Arc::clone(&sink) as Arc<dyn SessionLocatorSink>,
    );

    // Send each turn only after the prior drained to idle, so they run as two
    // distinct turns (back-to-back enqueues would chain into one drain and emit
    // a single agent_idle).
    for n in 1..=2 {
        dispatcher
            .send_message(
                agent.id,
                "hello",
                vec![],
                Uuid::now_v7(),
                Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
                OnBusy::Enqueue,
            )
            .await;
        within(
            &emitter,
            "agent_idle",
            emitter.wait_for_type("agent_idle", n),
        )
        .await;
    }

    assert_eq!(
        sink.persisted.lock().unwrap().len(),
        2,
        "each turn's capture event persists independently — never deduped"
    );
}

// ---------------------------------------------------------------------------
// Opt-in per-send completion signal (`send_message_awaiting_completion`).
//
// These cover the contract the workflow runtime + cross-agent forward resolver
// depend on: the handle fires exactly once at the turn's terminal, carrying the
// outcome and (for a completed turn) the captured text — and never hangs, even
// when the turn never starts or the stream truncates.
// ---------------------------------------------------------------------------

/// Unwrap an awaitable send to its completion receiver (the idle/FailFast path
/// never returns `Busy`).
fn accepted_completion(outcome: AwaitableSendOutcome) -> oneshot::Receiver<CompletionResult> {
    match outcome {
        AwaitableSendOutcome::Accepted { completion, .. } => completion,
        AwaitableSendOutcome::Busy => panic!("expected Accepted, got Busy"),
    }
}

/// Await a completion receiver under the shared timeout, asserting the sender
/// was not dropped.
async fn completion_within(rx: oneshot::Receiver<CompletionResult>) -> CompletionResult {
    tokio::time::timeout(WAIT, rx)
        .await
        .expect("completion signal within timeout")
        .expect("completion sender was not dropped")
}

#[tokio::test]
async fn awaited_send_completion_resolves_completed_with_captured_text() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, "hello", vec![], Uuid::now_v7(), factory)
            .await,
    );

    let result = completion_within(rx).await;
    assert_eq!(result.outcome, TurnOutcome::Completed);
    // MockScenario::Streaming emits three Text chunks echoing the prompt; the
    // captured text is their concatenation — sourced from the live stream, not
    // re-read from disk.
    assert_eq!(
        result.text,
        "Mock response to: hello — replied by mock harness."
    );
}

#[tokio::test]
async fn awaited_send_completion_excludes_thinking_text() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::StreamingWithThinking,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, "hello", vec![], Uuid::now_v7(), factory)
            .await,
    );

    let result = completion_within(rx).await;
    assert_eq!(result.outcome, TurnOutcome::Completed);
    // Only the two `Text` chunks — the interleaved `Thinking` chunk
    // ("secret reasoning") must not appear in forwardable output.
    assert_eq!(result.text, "visible-one visible-two");
}

/// A waiting workflow gets a delivered review as part of the turn's text, so
/// forwarding a review turn sends the review, not just "ack".
#[tokio::test]
async fn awaited_send_completion_includes_a_delivered_review() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let adapter: Arc<dyn HarnessAdapter> = Arc::new(ReviewTurnAdapter);
    let factory = TestFactory::with_adapters(
        [adapter],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, "review", vec![], Uuid::now_v7(), factory)
            .await,
    );

    let result = completion_within(rx).await;
    assert_eq!(result.outcome, TurnOutcome::Completed);
    assert_eq!(result.text, format!("{REVIEW_TEXT}\n\nack"));
}

#[tokio::test]
async fn awaited_send_completion_resolves_failed_on_dispatch_error() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::DispatchFails,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, "hello", vec![], Uuid::now_v7(), factory)
            .await,
    );

    let result = completion_within(rx).await;
    assert!(
        matches!(
            result.outcome,
            TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                ..
            }
        ),
        "a dispatch error resolves the handle as Failed, got {:?}",
        result.outcome
    );
    assert!(result.text.is_empty(), "a failed turn carries no text");
}

#[tokio::test]
async fn awaited_send_completion_resolves_cancelled_when_cancelled_mid_flight() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(
                agent.id,
                "long task",
                vec![],
                Uuid::now_v7(),
                factory,
            )
            .await,
    );

    within(
        &emitter,
        "turn_start (in flight)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    assert_eq!(
        dispatcher.cancel(agent.id, CancelSource::User),
        CancelOutcome::Requested,
    );

    let result = completion_within(rx).await;
    assert_eq!(
        result.outcome,
        TurnOutcome::Cancelled {
            source: CancelSource::User,
        },
    );
    assert!(result.text.is_empty(), "a cancelled turn carries no text");
}

#[tokio::test]
async fn awaited_send_completion_resolves_failure_when_record_send_fails() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::new(FailingJournal),
    );

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, "hello", vec![], Uuid::now_v7(), factory)
            .await,
    );

    let result = completion_within(rx).await;
    assert!(
        matches!(result.outcome, TurnOutcome::Failed { .. }),
        "a send whose journal write fails resolves the handle as a failure, got {:?}",
        result.outcome
    );
}

#[tokio::test]
async fn oversized_prompt_is_refused_before_it_is_journaled() {
    // A prompt past the CLI argument-list limit would fail at spawn with an
    // opaque E2BIG. The dispatcher refuses it first, and ahead of the journal:
    // nothing is recorded, so reload never resurrects a message that can't be
    // sent, and the failure event carries no send_id for the frontend to attach.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let journal = Arc::new(RecordingJournal::default());
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );
    let prompt = "x".repeat(MAX_PROMPT_BYTES + 1);

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, &prompt, vec![], Uuid::now_v7(), factory)
            .await,
    );

    let result = completion_within(rx).await;
    let TurnOutcome::Failed { message, .. } = &result.outcome else {
        panic!("expected a failed outcome, got {:?}", result.outcome);
    };
    assert!(message.contains("at most 768 KB"), "{message}");
    assert!(
        journal.sends.lock().unwrap().is_empty(),
        "a refused prompt is never journaled"
    );
    within(
        &emitter,
        "message_failed",
        emitter.wait_for_type("message_failed", 1),
    )
    .await;
    let events = emitter.snapshot();
    let failed = events
        .iter()
        .find(|(_, v)| v["type"] == "message_failed")
        .map(|(_, v)| v)
        .expect("message_failed emitted");
    assert!(
        failed["send_id"].is_null(),
        "no journaled send to attach: {failed}"
    );
    assert!(
        !events.iter().any(|(_, v)| v["type"] == "turn_start"),
        "no turn starts for a refused prompt: {events:?}"
    );
}

#[tokio::test]
async fn prompt_at_the_limit_with_an_attachment_is_refused() {
    // The CLI receives the prompt plus the attachment footer, so the footer
    // counts: a prompt that fits alone is refused once one attachment's line
    // pushes the dispatched text over.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let journal = Arc::new(RecordingJournal::default());
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );
    let prompt = "x".repeat(MAX_PROMPT_BYTES);
    let attachment = Attachment {
        label: "text-1".to_owned(),
        kind: AttachmentKind::Text,
        path: "/attachments/uuid__pasted-1.txt".to_owned(),
        original_name: "pasted-1.txt".to_owned(),
        dispatched_path: None,
    };

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(
                agent.id,
                &prompt,
                vec![attachment],
                Uuid::now_v7(),
                factory,
            )
            .await,
    );

    let result = completion_within(rx).await;
    assert!(
        matches!(&result.outcome, TurnOutcome::Failed { message, .. } if message.contains("at most 768 KB")),
        "refused on the dispatched size, got {:?}",
        result.outcome
    );
    assert!(journal.sends.lock().unwrap().is_empty());
}

#[tokio::test]
async fn prompt_at_the_size_limit_is_journaled_and_dispatched() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let journal = Arc::new(RecordingJournal::default());
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    );
    let prompt = "x".repeat(MAX_PROMPT_BYTES);

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, &prompt, vec![], Uuid::now_v7(), factory)
            .await,
    );

    let result = completion_within(rx).await;
    assert!(
        result.outcome == TurnOutcome::Completed,
        "at the limit the send goes through, got {:?}",
        result.outcome
    );
    assert_eq!(journal.sends.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn awaited_send_completion_resolves_failed_when_stream_truncates() {
    // Case (f): the stream ends with no terminal and no cancel. For an awaited
    // send the dispatcher synthesizes a Failed terminal so the handle resolves
    // rather than hanging — and (unlike the non-awaited path) emits a turn_end.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::TruncatedStream,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, "hello", vec![], Uuid::now_v7(), factory)
            .await,
    );

    let result = completion_within(rx).await;
    assert!(
        matches!(
            result.outcome,
            TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                ..
            }
        ),
        "a truncated stream resolves an awaited handle as Failed, got {:?}",
        result.outcome
    );

    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let events = emitter.snapshot();
    assert_eq!(
        count_type(&events, "turn_end"),
        1,
        "an awaited truncated turn synthesizes a terminal event (unlike the non-awaited path)"
    );
}

#[tokio::test]
async fn dropping_completion_receiver_does_not_disturb_the_turn() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    // Take the handle and immediately drop it — the actor must not panic or
    // stall when it later tries to fire a completion no one is awaiting.
    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, "hello", vec![], Uuid::now_v7(), factory)
            .await,
    );
    drop(rx);

    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    let events = emitter.snapshot();
    // The turn runs to its normal terminal regardless of the dropped receiver.
    assert_eq!(events.len(), 6);
    assert_eq!(event_type(&events[4].1), "turn_end");
    assert_eq!(events[4].1["outcome"]["status"], "completed");
}

#[tokio::test]
async fn awaited_send_completion_resolves_failed_when_locator_persist_fails() {
    // The sixth fire-site: a `SessionLocatorCaptured` whose persist fails
    // force-fails the turn (locator loss is an authoritative failure). The
    // awaited handle must resolve `Failed` rather than hang.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::sequence_with_locator_sink(
        [MockScenario::CapturesLocator(SessionLocator::Uuid(
            Uuid::now_v7(),
        ))],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
        Arc::new(NoopMetadataCache),
        Arc::new(FailingLocatorSink),
    );

    let rx = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, "hello", vec![], Uuid::now_v7(), factory)
            .await,
    );

    let result = completion_within(rx).await;
    assert!(
        matches!(
            result.outcome,
            TurnOutcome::Failed {
                kind: FailureKind::AdapterFailure,
                ..
            }
        ),
        "a locator-persist failure force-fails the turn and resolves the awaited handle, got {:?}",
        result.outcome
    );
    assert!(
        result.text.is_empty(),
        "a force-failed turn carries no text"
    );
}

#[tokio::test]
async fn failfast_send_to_mid_flight_agent_is_busy() {
    // Genuine contention: while a turn is actually running (terminal not yet
    // seen), a FailFast send must be refused. `CompletesOnSignal` parks the turn
    // mid-flight until released, so the contention is deterministic.
    let signal = Arc::new(tokio::sync::Notify::new());
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::CompletesOnSignal(Arc::clone(&signal)),
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let _running = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(
                agent.id,
                "first",
                vec![],
                Uuid::now_v7(),
                Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            )
            .await,
    );
    within(
        &emitter,
        "turn_start (mid-flight)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let outcome = dispatcher
        .send_message_awaiting_completion(agent.id, "second", vec![], Uuid::now_v7(), factory)
        .await;
    assert!(
        matches!(outcome, AwaitableSendOutcome::Busy),
        "a FailFast send to a genuinely mid-flight agent must be Busy",
    );
    // Release the parked turn so the actor can shut down cleanly.
    signal.notify_one();
}

/// Count `agent_idle` emissions recorded so far (matched on the wire `type`).
fn idle_count(emitter: &RecordingEmitter) -> usize {
    emitter
        .snapshot()
        .iter()
        .filter(|(_, p)| p.get("type").and_then(|t| t.as_str()) == Some("agent_idle"))
        .count()
}

#[tokio::test]
async fn failfast_resend_during_own_drain_is_accepted_not_busy() {
    // The post-terminal-drain accept, exercised deterministically: turn 1 emits
    // its terminal then *holds the stream open* (CompletesThenHolds), so the actor
    // is parked inside drain_turn after the terminal when the re-send arrives. The
    // re-send must be accepted via the in-drain arm (not the idle path) and run
    // once the hold releases — guarding the back-to-back `send`→`wait`→`send`
    // workflow shape against a spurious Busy.
    let signal = Arc::new(tokio::sync::Notify::new());
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::sequence(
        [
            MockScenario::CompletesThenHolds(Arc::clone(&signal)),
            MockScenario::Streaming,
        ],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let rx1 = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(
                agent.id,
                "first",
                vec![],
                Uuid::now_v7(),
                Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            )
            .await,
    );
    assert_eq!(completion_within(rx1).await.outcome, TurnOutcome::Completed);
    // Turn 1 is terminal but still held in drain — no idle yet, so the next accept
    // is provably via the in-drain arm rather than the parked-idle path.
    assert_eq!(
        idle_count(&emitter),
        0,
        "actor must still be draining turn 1"
    );

    let rx2 = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, "second", vec![], Uuid::now_v7(), factory)
            .await,
    );
    assert_eq!(
        idle_count(&emitter),
        0,
        "still no idle between the two turns"
    );

    // Release the hold so turn 1's drain finishes and the accepted turn 2 runs.
    signal.notify_one();
    assert_eq!(completion_within(rx2).await.outcome, TurnOutcome::Completed);
}

#[tokio::test]
async fn failfast_during_drain_with_queued_work_is_busy() {
    // The third arm of the FailFast condition: terminal_seen is true, but other
    // work is already queued — that is genuine contention and must stay Busy
    // (workflow "contention = step failure"), not be bridged like the empty-backlog
    // self-drain case.
    let signal = Arc::new(tokio::sync::Notify::new());
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::sequence(
        [
            MockScenario::CompletesThenHolds(Arc::clone(&signal)),
            MockScenario::Streaming,
        ],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let rx1 = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(
                agent.id,
                "first",
                vec![],
                Uuid::now_v7(),
                Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            )
            .await,
    );
    assert_eq!(completion_within(rx1).await.outcome, TurnOutcome::Completed);

    // Queue a second send while turn 1 is held in drain (Enqueue → backlog).
    let queued = accepted(
        dispatcher
            .send_message(
                agent.id,
                "queued",
                vec![],
                Uuid::now_v7(),
                Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
                OnBusy::Enqueue,
            )
            .await,
    );
    let _ = queued;

    // Now a FailFast send sees terminal_seen && non-empty backlog → Busy.
    let outcome = dispatcher
        .send_message_awaiting_completion(agent.id, "third", vec![], Uuid::now_v7(), factory)
        .await;
    assert!(
        matches!(outcome, AwaitableSendOutcome::Busy),
        "a FailFast send with other work already queued must be Busy",
    );
    signal.notify_one();
}

#[tokio::test]
async fn cancel_send_during_drain_resolves_accepted_awaitable_as_cancelled() {
    // Finding-1 guard: an awaitable send accepted into the backlog during the
    // post-terminal drain must, if cancelled before it runs, resolve its
    // completion as `Cancelled` — never strand the awaiter on a RecvError. The
    // dispatcher's "an accepted awaitable always resolves" contract must hold even
    // for this brief queued window.
    let signal = Arc::new(tokio::sync::Notify::new());
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::sequence(
        [
            MockScenario::CompletesThenHolds(Arc::clone(&signal)),
            MockScenario::Streaming,
        ],
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    let rx1 = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(
                agent.id,
                "first",
                vec![],
                Uuid::now_v7(),
                Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
            )
            .await,
    );
    assert_eq!(completion_within(rx1).await.outcome, TurnOutcome::Completed);

    // Accept a second send into the backlog during turn 1's drain, then cancel it.
    let send_id = Uuid::now_v7();
    let rx2 = accepted_completion(
        dispatcher
            .send_message_awaiting_completion(agent.id, "second", vec![], send_id, factory)
            .await,
    );
    dispatcher.cancel_send(send_id, &[agent.id], CancelSource::Workflow);

    let result = completion_within(rx2).await;
    assert!(
        matches!(
            result.outcome,
            TurnOutcome::Cancelled {
                source: CancelSource::Workflow
            }
        ),
        "a cancelled queued awaitable must resolve Cancelled, not a receiver error, got {:?}",
        result.outcome,
    );
    signal.notify_one();
}

// ---------------------------------------------------------------------------
// Per-agent current-turn wait (`wait_for_current_turn`).
//
// The manual cross-agent forward's source wait: await a turn the caller did
// *not* dispatch (no per-send handle) reaching its terminal, or resolve `Idle`
// at once when the agent has no in-flight turn. Carries only the outcome — the
// manual path reads forwarded text from disk after this resolves.
// ---------------------------------------------------------------------------

/// Await a current-turn wait under the shared timeout.
async fn current_turn_within(
    fut: impl std::future::Future<Output = CurrentTurnWait>,
) -> CurrentTurnWait {
    tokio::time::timeout(WAIT, fut)
        .await
        .expect("current-turn wait within timeout")
}

#[tokio::test]
async fn wait_for_current_turn_is_idle_for_a_never_dispatched_agent() {
    // No actor exists — there is no in-flight turn, so the source's latest
    // completed output (if any) is already on disk: resolve `Idle` at once.
    let dispatcher = Arc::new(Dispatcher::new());
    let outcome = current_turn_within(dispatcher.wait_for_current_turn(Uuid::now_v7())).await;
    assert_eq!(outcome, CurrentTurnWait::Idle);
}

#[tokio::test]
async fn wait_for_current_turn_is_idle_when_the_agent_already_finished() {
    // The agent ran a turn to completion and parked idle; a subsequent wait
    // resolves `Idle` (nothing in flight — read the just-completed turn off disk).
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let outcome = current_turn_within(dispatcher.wait_for_current_turn(agent.id)).await;
    assert_eq!(outcome, CurrentTurnWait::Idle);
}

#[tokio::test]
async fn duplicate_terminal_from_adapter_is_dropped() {
    // Sole-terminal contract guard: a contract-violating adapter that emits
    // two TurnEnds (the Claude multi-`result` background-agent regression was
    // exactly this bug class) must surface exactly ONE turn_end downstream.
    // Without the guard, the second terminal re-takes `captured_text` as
    // empty, re-fires waiters, overwrites the post-terminal stash, and
    // forwards a second turn_end to the frontend.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::DuplicateTerminal,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let events = emitter.snapshot();
    assert_eq!(
        count_type(&events, "turn_end"),
        1,
        "the duplicate terminal is dropped, not forwarded"
    );
    // The post-terminal content from the same violating stream is dropped at
    // the dispatcher boundary too — the turn is over on the wire, not just in
    // the frontend reducer. Only the pre-terminal chunk crosses.
    assert_eq!(
        count_type(&events, "content_chunk"),
        1,
        "post-terminal turn-scoped content is dropped"
    );
    assert!(
        !events.iter().any(|(_, v)| v.to_string().contains("stray")),
        "the stray post-terminal chunk never reaches the wire"
    );
    // The turn still parks cleanly: idle arrives after the (single) terminal.
    assert_eq!(count_type(&events, "agent_idle"), 1);
}

#[tokio::test]
async fn wait_for_current_turn_registers_mid_flight_and_resolves_terminal() {
    // The substantive contract: a wait registered while a turn is in flight
    // (one this surface did not dispatch) resolves with that turn's terminal.
    // `AwaitCancellation` parks the producer until the token fires, so the turn
    // is deterministically in flight when the wait registers. `join!` polls the
    // wait first — its `WaitForCurrentTurn` command lands on the actor's FIFO
    // *before* the cancel, so it registers mid-turn (not after the terminal),
    // then fires when the synthesized `Cancelled` terminal lands.
    //
    // The Completed / Failed outcomes plumb through the same `awaiters.fire` site
    // proven by the `send_message_awaiting_completion` suite above; this pins the
    // mid-flight registration + fire that is unique to the current-turn wait.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::AwaitCancellation,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "long task",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start (in flight)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let (outcome, ()) = tokio::join!(
        current_turn_within(dispatcher.wait_for_current_turn(agent.id)),
        async {
            assert_eq!(
                dispatcher.cancel(agent.id, CancelSource::User),
                CancelOutcome::Requested,
            );
        }
    );
    assert_eq!(
        outcome,
        CurrentTurnWait::Terminal {
            outcome: TurnOutcome::Cancelled {
                source: CancelSource::User,
            },
            text: String::new(),
        },
        "a cancelled turn carries no forwardable text",
    );
}

#[tokio::test]
async fn wait_for_current_turn_returns_captured_text_on_in_flight_completion() {
    // The stale-read fix: a turn that is in flight when the wait registers and
    // then *completes* resolves with the turn's text captured **live** — no disk
    // read, so an older completed turn can't mask it. `CompletesOnSignal` parks
    // after emitting its content (so the wait deterministically registers
    // mid-turn), then completes when the test releases it.
    let signal = Arc::new(tokio::sync::Notify::new());
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::CompletesOnSignal(Arc::clone(&signal)),
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "work",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start (in flight)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let (outcome, ()) = tokio::join!(
        current_turn_within(dispatcher.wait_for_current_turn(agent.id)),
        async {
            // The wait registered mid-turn on the first poll; release the turn.
            signal.notify_one();
        }
    );
    assert_eq!(
        outcome,
        CurrentTurnWait::Terminal {
            outcome: TurnOutcome::Completed,
            text: "fresh-live-output".to_owned(),
        },
        "the completing in-flight turn's text is captured live, not read from disk",
    );
}

#[tokio::test]
async fn wait_for_current_turn_resolves_when_registered_after_the_terminal() {
    // A wait that arrives during the post-terminal enrichment-drain window (the
    // turn already terminated, the actor is still draining the stream) must be
    // answered with the stashed outcome, not registered against a turn that will
    // never fire again. `CodexPostTerminalEnrichment` emits a terminal then more
    // events, holding the actor inside `drain_turn` after the terminal — but
    // because that drain is near-instant, accept either the stashed `Terminal`
    // (registered post-terminal in-loop) or `Idle` (the actor already parked):
    // both are correct, and neither hangs.
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let factory = TestFactory::new(
        MockScenario::CodexPostTerminalEnrichment,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );

    dispatcher
        .send_message(
            agent.id,
            "hello",
            vec![],
            Uuid::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    // After the turn fully settled, the wait never hangs and reports a terminal
    // (idle) rather than blocking on an already-finished turn.
    let outcome = current_turn_within(dispatcher.wait_for_current_turn(agent.id)).await;
    assert!(
        matches!(
            outcome,
            CurrentTurnWait::Idle
                | CurrentTurnWait::Terminal {
                    outcome: TurnOutcome::Completed,
                    ..
                }
        ),
        "a wait after the terminal resolves without hanging, got {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// Maintenance turns — compactions and context reports, the other two kinds of
// work an agent's actor runs.
//
// These pin the ways a maintenance turn must behave *identically* to a send (it
// queues, streams, cancels, and parks idle the same way) and the ways it must
// not (it journals nothing at all, it is not removable as a queued message, and
// it never resolves a current-turn waiter with a conversational terminal). The
// two kinds share every one of those properties, so the report cases below are a
// deliberate mirror of the compaction cases above rather than a new contract.
// ---------------------------------------------------------------------------

/// What [`maintenance_fixture`] hands a test: the dispatcher under test, its
/// recording emitter and journal, the agent, and the factory its actor is built
/// from (already a trait object, since both `send_message` and `compact_agent`
/// take one).
type MaintenanceFixture = (
    Arc<Dispatcher>,
    Arc<RecordingEmitter>,
    Arc<RecordingJournal>,
    AgentRecord,
    Arc<dyn DispatchContextFactory>,
);

/// Stand up a dispatcher + agent whose actor runs `scenarios` in order, with a
/// journal the test can inspect. Mirrors the per-test boilerplate above; the
/// maintenance suite needs the journal on every case, since "nothing was
/// written" is most of what it asserts.
fn maintenance_fixture(scenarios: impl IntoIterator<Item = MockScenario>) -> MaintenanceFixture {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let journal = Arc::new(RecordingJournal::default());
    let agent = agent_record();
    let factory = TestFactory::sequence(
        scenarios,
        agent.clone(),
        Arc::clone(&emitter),
        Arc::clone(&journal) as Arc<dyn ConversationJournal>,
    ) as Arc<dyn DispatchContextFactory>;
    (dispatcher, emitter, journal, agent, factory)
}

/// Assert the journal holds nothing whatsoever. Deliberately exhaustive over
/// every record kind rather than "no `Send`": the rule being protected is that a
/// maintenance turn leaves **no** durable trace, and an outcome marker or a
/// send↔turn link would each be a visible transcript artifact for a turn the
/// user never sent.
fn assert_journal_untouched(journal: &RecordingJournal, after: &str) {
    assert!(
        journal.sends.lock().unwrap().is_empty(),
        "journaled a send ({after})"
    );
    assert!(
        journal.outcomes.lock().unwrap().is_empty(),
        "journaled an outcome marker ({after})"
    );
    assert!(
        journal.links.lock().unwrap().is_empty(),
        "journaled a send↔turn link ({after})"
    );
}

/// The `message_id` of every `turn_start`, in emission order.
fn started_message_ids(emitter: &RecordingEmitter) -> Vec<MessageId> {
    emitter
        .snapshot()
        .iter()
        .filter(|(_, v)| event_type(v) == "turn_start")
        .map(|(_, v)| extract_message_id(v))
        .collect()
}

/// Find the single emitted event of wire `type`, panicking if it isn't unique.
fn sole_event(emitter: &RecordingEmitter, ty: &str) -> serde_json::Value {
    let matching: Vec<serde_json::Value> = emitter
        .snapshot()
        .iter()
        .filter(|(_, v)| event_type(v) == ty)
        .map(|(_, v)| v.clone())
        .collect();
    assert_eq!(matching.len(), 1, "expected exactly one {ty}: {matching:?}");
    matching.into_iter().next().unwrap()
}

#[tokio::test]
async fn compaction_on_an_idle_agent_runs_at_once_and_parks_idle() {
    // The baseline: a compaction is a turn like any other on the wire —
    // `TurnStart` correlated to the receipt the caller got, the harness's usage
    // on the terminal, then `AgentIdle`. The frontend renders its row entirely
    // from these, so they have to be the same events a send produces.
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::CompactsSuccessfully]);
    let send_id = SendId::now_v7();

    let message_id = dispatcher.compact_agent(agent.id, send_id, &factory);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let start = sole_event(&emitter, "turn_start");
    assert_eq!(
        extract_message_id(&start),
        message_id,
        "TurnStart must correlate to the receipt compact_agent returned"
    );
    assert_eq!(
        start["send_id"].as_str().unwrap(),
        send_id.to_string(),
        "TurnStart must carry the send_id the caller can cancel with"
    );

    let end = sole_event(&emitter, "turn_end");
    assert_eq!(extract_turn_id(&end), extract_turn_id(&start));
    assert_eq!(end["outcome"]["status"].as_str(), Some("completed"));
    assert_eq!(
        end["usage"]["context_tokens_after_turn"].as_u64(),
        Some(18_000),
        "the post-compaction occupancy must reach the frontend"
    );

    // `AgentIdle` is last, exactly as for a send.
    let types: Vec<String> = emitter
        .snapshot()
        .iter()
        .map(|(_, v)| event_type(v).to_owned())
        .collect();
    assert_eq!(types, ["turn_start", "liveness", "turn_end", "agent_idle"]);
    assert_journal_untouched(&journal, "a completed compaction");
}

#[tokio::test]
async fn compaction_queues_behind_the_running_turn_and_an_earlier_queued_send() {
    // A compaction takes its FIFO place like any other work: it must not jump the
    // queue (it would compact away context the queued send was written against)
    // and it must not be starved.
    let (dispatcher, emitter, _journal, agent, factory) = maintenance_fixture([
        MockScenario::AwaitCancellation,
        MockScenario::Streaming,
        MockScenario::CompactsSuccessfully,
    ]);

    let running = accepted(
        dispatcher
            .send_message(
                agent.id,
                "first",
                vec![],
                SendId::now_v7(),
                Arc::clone(&factory),
                OnBusy::Enqueue,
            )
            .await,
    );
    within(
        &emitter,
        "turn_start (running)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let queued_send = accepted(
        dispatcher
            .send_message(
                agent.id,
                "second",
                vec![],
                SendId::now_v7(),
                Arc::clone(&factory),
                OnBusy::Enqueue,
            )
            .await,
    );
    let compaction = dispatcher.compact_agent(agent.id, SendId::now_v7(), &factory);

    assert_eq!(
        started_message_ids(&emitter),
        vec![running],
        "the compaction must not start while other work is in flight or queued"
    );

    // Release the running turn; the backlog drains in order. (`cancel`, not
    // `cancel_agent` — the latter would clear the backlog we're asserting on.)
    assert_eq!(
        dispatcher.cancel(agent.id, CancelSource::User),
        CancelOutcome::Requested
    );
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert_eq!(
        started_message_ids(&emitter),
        vec![running, queued_send, compaction],
        "the compaction runs only after both earlier items terminate"
    );
}

#[tokio::test]
async fn a_completed_compaction_journals_nothing() {
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::CompactsSuccessfully]);
    dispatcher.compact_agent(agent.id, SendId::now_v7(), &factory);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert_journal_untouched(&journal, "a completed compaction");
}

#[tokio::test]
async fn a_failed_compaction_journals_nothing() {
    // The case most likely to regress: a *failed* send journals an outcome
    // marker, and a compaction takes the same terminal path to get there.
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::CompactionFails]);
    dispatcher.compact_agent(agent.id, SendId::now_v7(), &factory);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let end = sole_event(&emitter, "turn_end");
    assert_eq!(
        end["outcome"]["status"].as_str(),
        Some("failed"),
        "precondition: the harness declined, so the turn failed"
    );
    assert!(
        end["usage"].is_null(),
        "a refused compaction withholds usage rather than blanking the context bar"
    );
    assert_journal_untouched(&journal, "a failed compaction");
}

#[tokio::test]
async fn a_cancelled_compaction_journals_nothing() {
    // The dispatcher *synthesizes* this terminal, which is a second, independent
    // journal-write path from the adapter-terminal one above.
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::CompactionAwaitsCancellation]);
    let send_id = SendId::now_v7();
    dispatcher.compact_agent(agent.id, send_id, &factory);
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    dispatcher.cancel_send(send_id, &[agent.id], CancelSource::User);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let end = sole_event(&emitter, "turn_end");
    assert_eq!(
        end["outcome"]["status"].as_str(),
        Some("cancelled"),
        "cancel-send on the compaction's own send_id cancels it"
    );
    assert_journal_untouched(&journal, "a cancelled compaction");
}

#[tokio::test]
async fn cancel_send_drops_a_queued_compaction_with_message_cancelled() {
    // A queued compaction is dropped by the same signal a queued send is, so the
    // frontend's pending entry resolves through a path it already handles.
    let (dispatcher, emitter, journal, agent, factory) = maintenance_fixture([
        MockScenario::AwaitCancellation,
        MockScenario::CompactsSuccessfully,
    ]);

    let running_send_id = SendId::now_v7();
    dispatcher
        .send_message(
            agent.id,
            "first",
            vec![],
            running_send_id,
            Arc::clone(&factory),
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start (running)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let compaction_send_id = SendId::now_v7();
    let compaction = dispatcher.compact_agent(agent.id, compaction_send_id, &factory);
    dispatcher.cancel_send(compaction_send_id, &[agent.id], CancelSource::User);
    within(
        &emitter,
        "message_cancelled",
        emitter.wait_for_type("message_cancelled", 1),
    )
    .await;

    let cancelled = sole_event(&emitter, "message_cancelled");
    assert_eq!(extract_message_id(&cancelled), compaction);

    // Drain the running send so the assertion below covers a settled agent.
    assert_eq!(
        dispatcher.cancel(agent.id, CancelSource::User),
        CancelOutcome::Requested
    );
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert_eq!(
        started_message_ids(&emitter).len(),
        1,
        "the dropped compaction must never have started"
    );
    // The running *send* journals normally; only the compaction is absent.
    assert_eq!(journal.sends.lock().unwrap().len(), 1);
    assert_eq!(journal.outcomes.lock().unwrap().len(), 1);
    assert!(journal.links.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cancel_agent_drains_a_running_compaction_like_a_send() {
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::CompactionAwaitsCancellation]);
    dispatcher.compact_agent(agent.id, SendId::now_v7(), &factory);
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    assert_eq!(
        dispatcher.cancel_agent(agent.id, CancelSource::User),
        CancelOutcome::Requested
    );
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    assert_eq!(
        sole_event(&emitter, "turn_end")["outcome"]["status"].as_str(),
        Some("cancelled")
    );
    assert_journal_untouched(&journal, "a compaction stopped by cancel-agent");
    // The actor stays alive and idle, ready for new work.
    assert_eq!(dispatcher.running_turn_kind(agent.id).await, None);
}

#[tokio::test]
async fn a_queued_compaction_is_not_removable_as_a_queued_message() {
    // `remove_queued_message` exists to hand the user's text back to the
    // composer. A compaction has none, so it answers `NotRemovable` — and, the
    // part that matters, leaves the work queued rather than dropping something
    // the caller could not restore. Reporting `NotQueued` here would be a lie
    // about an item that is still going to run.
    let (dispatcher, emitter, _journal, agent, factory) = maintenance_fixture([
        MockScenario::AwaitCancellation,
        MockScenario::CompactsSuccessfully,
    ]);

    dispatcher
        .send_message(
            agent.id,
            "first",
            vec![],
            SendId::now_v7(),
            Arc::clone(&factory),
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start (running)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let compaction = dispatcher.compact_agent(agent.id, SendId::now_v7(), &factory);
    assert_eq!(
        dispatcher
            .remove_queued_message(agent.id, compaction)
            .await
            .unwrap_err(),
        RemoveQueuedMessageError::NotRemovable
    );

    assert_eq!(
        dispatcher.cancel(agent.id, CancelSource::User),
        CancelOutcome::Requested
    );
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert!(
        started_message_ids(&emitter).contains(&compaction),
        "the refused removal must have left the compaction queued, not dropped it"
    );
}

#[tokio::test]
async fn an_unsupported_compaction_fails_the_message_without_starting_a_turn() {
    // The defense-in-depth path: the app layer gates on the harness capability
    // first, so reaching the adapter's refusal means a caller bypassed it. It has
    // to surface the way any other pre-stream `DispatchError` does — a
    // `MessageFailed` with no `send_id` (nothing durable to reconstruct), no
    // `TurnStart`, and an agent that still works afterwards.
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::Streaming]);

    dispatcher.compact_agent(agent.id, SendId::now_v7(), &factory);
    within(
        &emitter,
        "message_failed",
        emitter.wait_for_type("message_failed", 1),
    )
    .await;

    let failed = sole_event(&emitter, "message_failed");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("does not support this operation"),
        "got: {failed:?}"
    );
    assert!(
        failed["send_id"].is_null(),
        "nothing was journaled, so the frontend must invent no transcript row"
    );
    assert_eq!(count_type(&emitter.snapshot(), "turn_start"), 0);
    assert_journal_untouched(&journal, "a refused compaction");

    // Still usable: an ordinary send runs on the same actor.
    dispatcher
        .send_message(
            agent.id,
            "after",
            vec![],
            SendId::now_v7(),
            factory,
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start (later send)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
}

/// Register a current-turn wait against `agent_id`'s running turn, proving the
/// actor **serviced and deliberately withheld** it, and return the still-pending
/// future.
///
/// Three steps, each load-bearing:
///
/// 1. Poll the wait once. `wait_for_current_turn` sends its command to the actor
///    *synchronously*, before its first await, so one poll puts the command on
///    the actor's FIFO. The `Pending` it returns proves only that no reply has
///    arrived yet — not that the actor has seen it.
/// 2. Round-trip `running_turn_kind`, whose `PeekCurrentTurn` lands on that same
///    FIFO *behind* the wait. Its reply cannot come back until the wait was
///    processed first, and the `expected` kind it carries is a second assertion:
///    the wait bound to the turn the test means it to.
/// 3. Poll again. Now `Pending` means the actor saw the wait and chose to hold
///    it, which is the actual contract — without this step a regression that
///    answered the wait immediately would still look identical to one that had
///    not yet reached it.
///
/// **Call this before releasing whatever ends the turn.** Step 2's ordering
/// proof only establishes *mid-turn* registration while the stream has no event
/// ready: `drain_turn`'s `select!` is `biased` toward the stream, so a terminal
/// made ready first would be processed ahead of a command already in the
/// mailbox, and this helper would then be proving mid-*drain* registration
/// instead.
async fn register_current_turn_wait<'a>(
    dispatcher: &'a Arc<Dispatcher>,
    agent_id: AgentId,
    expected: TurnKind,
    label: &str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = CurrentTurnWait> + Send + 'a>> {
    let mut fut = Box::pin(dispatcher.wait_for_current_turn(agent_id));
    assert!(
        futures::poll!(fut.as_mut()).is_pending(),
        "{label}: the wait resolved before it could even be registered"
    );
    assert_eq!(
        dispatcher.running_turn_kind(agent_id).await,
        Some(expected),
        "{label}: the wait did not register against a running {expected:?} turn"
    );
    assert!(
        futures::poll!(fut.as_mut()).is_pending(),
        "{label}: the actor answered the wait instead of holding it until drain"
    );
    fut
}

async fn compaction_waiters_resolve_idle_at_drain(fail: bool) {
    let start_terminal = Arc::new(tokio::sync::Notify::new());
    let end_stream = Arc::new(tokio::sync::Notify::new());
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::CompactionOnSignals {
            start_terminal: Arc::clone(&start_terminal),
            end_stream: Arc::clone(&end_stream),
            fail,
        }]);
    dispatcher.compact_agent(agent.id, SendId::now_v7(), &factory);
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    // Window 1: mid-compaction. The producer is parked before its terminal, so
    // the stream has nothing ready and the helper's ordering proof establishes a
    // genuinely *mid-turn* registration. Registering before the release below is
    // what makes that true — see the helper's contract.
    let mut mid = register_current_turn_wait(
        &dispatcher,
        agent.id,
        TurnKind::Compaction,
        "mid-compaction",
    )
    .await;

    start_terminal.notify_one();
    within(&emitter, "turn_end", emitter.wait_for_type("turn_end", 1)).await;

    // Window 2: the terminal has been emitted and the stream is still open. The
    // mid-turn waiter must *still* be pending — resolving here is the bug this
    // test exists for: the `Idle` answer sends the caller to the session file,
    // which the harness has not finished writing until its process is reaped.
    assert!(
        futures::poll!(mid.as_mut()).is_pending(),
        "a compaction waiter must not resolve at the terminal event"
    );
    // A wait arriving in this window gets the same treatment. The helper's
    // `Some(Compaction)` assertion doubles here as the proof that a compaction
    // reports running until its stream drains rather than until its terminal.
    let late =
        register_current_turn_wait(&dispatcher, agent.id, TurnKind::Compaction, "post-terminal")
            .await;

    end_stream.notify_one();
    assert_eq!(current_turn_within(mid).await, CurrentTurnWait::Idle);
    assert_eq!(current_turn_within(late).await, CurrentTurnWait::Idle);
    assert_journal_untouched(&journal, "a compaction with current-turn waiters");
}

#[tokio::test]
async fn a_successful_compactions_waiters_resolve_idle_at_drain() {
    compaction_waiters_resolve_idle_at_drain(false).await;
}

#[tokio::test]
async fn a_failed_compactions_waiters_resolve_idle_at_drain() {
    // The verdict does not change the answer: a compaction has no conversational
    // output to forward whether or not it succeeded, and its file is settled at
    // the same moment either way.
    compaction_waiters_resolve_idle_at_drain(true).await;
}

#[tokio::test]
async fn a_cancelled_compactions_waiter_resolves_idle_not_cancelled() {
    // A *send* cancelled mid-flight resolves its waiter `Terminal { Cancelled }`,
    // which the forward path invalidates on. A compaction has no turn to
    // invalidate — the caller should read disk, exactly as for the other
    // outcomes.
    let (dispatcher, emitter, _journal, agent, factory) =
        maintenance_fixture([MockScenario::CompactionAwaitsCancellation]);
    let send_id = SendId::now_v7();
    dispatcher.compact_agent(agent.id, send_id, &factory);
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let waiter = register_current_turn_wait(
        &dispatcher,
        agent.id,
        TurnKind::Compaction,
        "mid-compaction",
    )
    .await;
    dispatcher.cancel_send(send_id, &[agent.id], CancelSource::User);
    assert_eq!(current_turn_within(waiter).await, CurrentTurnWait::Idle);
}

#[tokio::test]
async fn a_send_queued_behind_a_compaction_is_unaffected_by_its_waiter() {
    // The waiter binds to the compaction that was current when the actor
    // processed it — it must not slide onto the send behind it, and the send must
    // run and journal exactly as if no waiter existed.
    let start_terminal = Arc::new(tokio::sync::Notify::new());
    let end_stream = Arc::new(tokio::sync::Notify::new());
    let (dispatcher, emitter, journal, agent, factory) = maintenance_fixture([
        MockScenario::CompactionOnSignals {
            start_terminal: Arc::clone(&start_terminal),
            end_stream: Arc::clone(&end_stream),
            fail: false,
        },
        MockScenario::Streaming,
    ]);

    let compaction = dispatcher.compact_agent(agent.id, SendId::now_v7(), &factory);
    within(
        &emitter,
        "turn_start (compaction)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let waiter = register_current_turn_wait(
        &dispatcher,
        agent.id,
        TurnKind::Compaction,
        "mid-compaction",
    )
    .await;
    let queued = accepted(
        dispatcher
            .send_message(
                agent.id,
                "after the compaction",
                vec![],
                SendId::now_v7(),
                factory,
                OnBusy::Enqueue,
            )
            .await,
    );

    start_terminal.notify_one();
    end_stream.notify_one();
    assert_eq!(current_turn_within(waiter).await, CurrentTurnWait::Idle);

    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert_eq!(started_message_ids(&emitter), vec![compaction, queued]);
    let sends = journal.sends.lock().unwrap();
    assert_eq!(
        sends.len(),
        1,
        "only the send is journaled; the compaction before it is not"
    );
    assert_eq!(sends[0].1, "after the compaction");
}

// ---------------------------------------------------------------------------
// Context reports — the same work item as a compaction, with a different ask.
//
// Every property asserted above for a compaction holds here; these cases exist
// because "identical behaviour" is a claim about the code, and the code reaches
// it through separate `WorkPayload` and `TurnKind` variants that a future change
// could give divergent arms without any test noticing.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_context_report_on_an_idle_agent_runs_at_once_and_parks_idle() {
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::ReportsContext]);
    let send_id = SendId::now_v7();

    let message_id = dispatcher.context_report_agent(agent.id, send_id, &factory);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let start = sole_event(&emitter, "turn_start");
    assert_eq!(
        extract_message_id(&start),
        message_id,
        "TurnStart must correlate to the receipt context_report_agent returned"
    );
    assert_eq!(
        start["send_id"].as_str().unwrap(),
        send_id.to_string(),
        "TurnStart must carry the send_id the caller can cancel with"
    );

    let report = sole_event(&emitter, "context_report");
    assert_eq!(
        report["report"]["max_tokens"].as_u64(),
        Some(200_000),
        "the decoded report must reach the frontend: {report:?}"
    );

    let end = sole_event(&emitter, "turn_end");
    assert_eq!(extract_turn_id(&end), extract_turn_id(&start));
    assert_eq!(end["outcome"]["status"].as_str(), Some("completed"));
    assert!(
        end["usage"].is_null(),
        "a report makes no model call; a zero-valued usage record would make the \
         newest usage-bearing turn a free one with no window: {end:?}"
    );

    let types: Vec<String> = emitter
        .snapshot()
        .iter()
        .map(|(_, v)| event_type(v).to_owned())
        .collect();
    assert_eq!(
        types,
        ["turn_start", "context_report", "turn_end", "agent_idle"]
    );
    assert_journal_untouched(&journal, "a completed context report");
}

#[tokio::test]
async fn a_context_report_queues_behind_the_running_turn_and_an_earlier_queued_send() {
    // A report takes its FIFO place like any other work. It must not jump the
    // queue — it would then measure a window the queued send is about to change,
    // and report a number that is already stale when it renders.
    let (dispatcher, emitter, _journal, agent, factory) = maintenance_fixture([
        MockScenario::AwaitCancellation,
        MockScenario::Streaming,
        MockScenario::ReportsContext,
    ]);

    let running = dispatcher
        .send_message(
            agent.id,
            "running",
            vec![],
            SendId::now_v7(),
            Arc::clone(&factory),
            OnBusy::Enqueue,
        )
        .await;
    let SendOutcome::Accepted(running) = running else {
        panic!("the first send must be accepted: {running:?}");
    };
    within(
        &emitter,
        "turn_start (running)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let queued_send = dispatcher
        .send_message(
            agent.id,
            "queued",
            vec![],
            SendId::now_v7(),
            Arc::clone(&factory),
            OnBusy::Enqueue,
        )
        .await;
    let SendOutcome::Accepted(queued_send) = queued_send else {
        panic!("the second send must be accepted: {queued_send:?}");
    };

    let report = dispatcher.context_report_agent(agent.id, SendId::now_v7(), &factory);
    assert_eq!(
        started_message_ids(&emitter),
        vec![running],
        "the report must not start while other work is in flight or queued"
    );

    assert_eq!(
        dispatcher.cancel(agent.id, CancelSource::User),
        CancelOutcome::Requested
    );
    within(
        &emitter,
        "turn_start (all three)",
        emitter.wait_for_type("turn_start", 3),
    )
    .await;
    assert_eq!(
        started_message_ids(&emitter),
        vec![running, queued_send, report],
        "the report runs only after both earlier items terminate"
    );
}

#[tokio::test]
async fn a_failed_context_report_journals_nothing() {
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::ContextReportFails]);

    dispatcher.context_report_agent(agent.id, SendId::now_v7(), &factory);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let end = sole_event(&emitter, "turn_end");
    assert_eq!(end["outcome"]["status"].as_str(), Some("failed"));
    assert_eq!(
        count_type(&emitter.snapshot(), "context_report"),
        0,
        "a failed run has no report to file"
    );
    assert_journal_untouched(&journal, "a failed context report");
}

#[tokio::test]
async fn a_cancelled_context_report_journals_nothing() {
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::ContextReportAwaitsCancellation]);
    let send_id = SendId::now_v7();

    dispatcher.context_report_agent(agent.id, send_id, &factory);
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    dispatcher.cancel_send(send_id, &[agent.id], CancelSource::User);
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;

    let end = sole_event(&emitter, "turn_end");
    assert_eq!(
        end["outcome"]["status"].as_str(),
        Some("cancelled"),
        "cancel-send on the report's own send_id cancels it"
    );
    assert_journal_untouched(&journal, "a cancelled context report");
}

#[tokio::test]
async fn a_cancelled_context_reports_waiter_resolves_idle_not_cancelled() {
    // Same answer a compaction gives, and for the same reason: there is no
    // conversational turn to invalidate, so the caller should read disk.
    let (dispatcher, emitter, _journal, agent, factory) =
        maintenance_fixture([MockScenario::ContextReportAwaitsCancellation]);
    let send_id = SendId::now_v7();
    dispatcher.context_report_agent(agent.id, send_id, &factory);
    within(
        &emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    // The helper's own assertion doubles as the proof that a report reports
    // running for the whole drain, and reports its own kind while doing so.
    let waiter =
        register_current_turn_wait(&dispatcher, agent.id, TurnKind::ContextReport, "mid-report")
            .await;
    dispatcher.cancel_send(send_id, &[agent.id], CancelSource::User);
    assert_eq!(current_turn_within(waiter).await, CurrentTurnWait::Idle);
}

#[tokio::test]
async fn a_queued_context_report_is_not_removable_as_a_queued_message() {
    let (dispatcher, emitter, _journal, agent, factory) = maintenance_fixture([
        MockScenario::AwaitCancellation,
        MockScenario::ReportsContext,
    ]);

    dispatcher
        .send_message(
            agent.id,
            "first",
            vec![],
            SendId::now_v7(),
            Arc::clone(&factory),
            OnBusy::Enqueue,
        )
        .await;
    within(
        &emitter,
        "turn_start (running)",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;

    let report = dispatcher.context_report_agent(agent.id, SendId::now_v7(), &factory);
    assert_eq!(
        dispatcher
            .remove_queued_message(agent.id, report)
            .await
            .unwrap_err(),
        RemoveQueuedMessageError::NotRemovable
    );

    assert_eq!(
        dispatcher.cancel(agent.id, CancelSource::User),
        CancelOutcome::Requested
    );
    within(
        &emitter,
        "agent_idle",
        emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert!(
        started_message_ids(&emitter).contains(&report),
        "the refused removal must have left the report queued, not dropped it"
    );
}

#[tokio::test]
async fn an_unsupported_context_report_fails_the_message_without_starting_a_turn() {
    let (dispatcher, emitter, journal, agent, factory) =
        maintenance_fixture([MockScenario::Streaming]);

    dispatcher.context_report_agent(agent.id, SendId::now_v7(), &factory);
    within(
        &emitter,
        "message_failed",
        emitter.wait_for_type("message_failed", 1),
    )
    .await;

    let failed = sole_event(&emitter, "message_failed");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("does not support this operation"),
        "got: {failed:?}"
    );
    assert!(
        failed["send_id"].is_null(),
        "nothing was journaled, so the frontend must invent no transcript row"
    );
    assert_eq!(count_type(&emitter.snapshot(), "turn_start"), 0);
    assert_journal_untouched(&journal, "a refused context report");
}

mod accepts_now_and_caller_chosen_message_ids {
    use super::*;
    use switchboard_dispatcher::SendOptions;

    fn setup(
        scenario: MockScenario,
    ) -> (
        Arc<Dispatcher>,
        Arc<RecordingEmitter>,
        AgentRecord,
        Arc<TestFactory>,
    ) {
        let dispatcher = Arc::new(Dispatcher::new());
        let emitter = Arc::new(RecordingEmitter::new());
        let agent = agent_record();
        let factory = TestFactory::new(
            scenario,
            agent.clone(),
            Arc::clone(&emitter),
            noop_journal(),
        );
        (dispatcher, emitter, agent, factory)
    }

    async fn enqueue(dispatcher: &Dispatcher, agent: &AgentRecord, factory: &Arc<TestFactory>) {
        accepted(
            dispatcher
                .send_message(
                    agent.id,
                    "go",
                    vec![],
                    Uuid::now_v7(),
                    Arc::clone(factory) as Arc<dyn DispatchContextFactory>,
                    OnBusy::Enqueue,
                )
                .await,
        );
    }

    #[tokio::test]
    async fn true_with_no_actor_and_after_the_turn_false_mid_turn() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let (dispatcher, emitter, agent, factory) =
            setup(MockScenario::CompletesOnSignal(Arc::clone(&gate)));
        assert!(
            dispatcher.accepts_now(agent.id).await,
            "no actor: a send would spawn one"
        );
        enqueue(&dispatcher, &agent, &factory).await;
        within(
            &emitter,
            "turn_start",
            emitter.wait_for_type("turn_start", 1),
        )
        .await;
        assert!(
            !dispatcher.accepts_now(agent.id).await,
            "a turn is in flight"
        );
        gate.notify_waiters();
        within(
            &emitter,
            "agent_idle",
            emitter.wait_for_type("agent_idle", 1),
        )
        .await;
        assert!(
            dispatcher.accepts_now(agent.id).await,
            "idle with an empty backlog"
        );
    }

    #[tokio::test]
    async fn true_after_the_terminal_during_the_drain_and_false_with_a_queued_item() {
        let hold = Arc::new(tokio::sync::Notify::new());
        let (dispatcher, emitter, agent, factory) =
            setup(MockScenario::CompletesThenHolds(Arc::clone(&hold)));
        enqueue(&dispatcher, &agent, &factory).await;
        within(&emitter, "turn_end", emitter.wait_for_type("turn_end", 1)).await;
        // The terminal passed; the stream is still open (post-terminal drain).
        assert!(
            dispatcher.accepts_now(agent.id).await,
            "the fail-fast admission arm would accept here, so this must agree"
        );
        enqueue(&dispatcher, &agent, &factory).await;
        assert!(
            !dispatcher.accepts_now(agent.id).await,
            "something is queued behind the drain"
        );
        hold.notify_waiters();
        hold.notify_waiters();
    }

    #[tokio::test]
    async fn false_while_closing() {
        // Shut the agent down during its post-terminal drain: the turn has
        // ended and nothing is queued, so only the closing check can refuse.
        let hold = Arc::new(tokio::sync::Notify::new());
        let (dispatcher, emitter, agent, factory) =
            setup(MockScenario::CompletesThenHolds(Arc::clone(&hold)));
        enqueue(&dispatcher, &agent, &factory).await;
        within(&emitter, "turn_end", emitter.wait_for_type("turn_end", 1)).await;
        assert!(
            dispatcher.accepts_now(agent.id).await,
            "free during the drain"
        );
        let closing = Arc::clone(&dispatcher);
        let agent_id = agent.id;
        let shutdown = tokio::spawn(async move {
            closing
                .shutdown_agent(agent_id, CancelSource::Shutdown)
                .await;
        });
        tokio::task::yield_now().await;
        assert!(!dispatcher.accepts_now(agent.id).await, "closing refuses");
        hold.notify_waiters();
        shutdown.await.unwrap();
        assert!(dispatcher.accepts_now(agent.id).await, "the slot is gone");
    }

    #[tokio::test]
    async fn a_caller_chosen_message_id_is_on_turn_start_and_the_user_message_is_announced() {
        let (dispatcher, emitter, agent, factory) = setup(MockScenario::Streaming);
        let chosen = Uuid::now_v7();
        let returned = accepted(
            dispatcher
                .send_message_with(
                    agent.id,
                    "go",
                    vec![],
                    Uuid::now_v7(),
                    Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
                    OnBusy::Enqueue,
                    SendOptions {
                        message_id: Some(chosen),
                        emit_user_message: true,
                        announce_accepted: false,
                    },
                )
                .await,
        );
        assert_eq!(returned, chosen);
        within(
            &emitter,
            "agent_idle",
            emitter.wait_for_type("agent_idle", 1),
        )
        .await;
        let events = emitter.snapshot();
        let start = events
            .iter()
            .find(|(_, v)| event_type(v) == "turn_start")
            .expect("a turn_start");
        assert_eq!(extract_message_id(&start.1), chosen);
        assert!(
            events.iter().any(|(_, v)| event_type(v) == "user_message"),
            "the option announces the user message"
        );
    }

    #[tokio::test]
    async fn a_caller_chosen_message_id_survives_an_early_failure() {
        // The id must reach the event that fails a send before any turn
        // starts, or an observer registered under it could never see the
        // failure.
        let dispatcher = Arc::new(Dispatcher::new());
        let emitter = Arc::new(RecordingEmitter::new());
        let agent = agent_record();
        let factory = TestFactory::new(
            MockScenario::Streaming,
            agent.clone(),
            Arc::clone(&emitter),
            noop_journal(),
        );
        let factory = Arc::new(TestFactory {
            refuse_at_start: Some("held elsewhere".to_owned()),
            hold_preflight: None,
            adapters: Mutex::new(std::collections::VecDeque::new()),
            last: Arc::clone(&factory.last),
            agent: agent.clone(),
            emitter: Arc::clone(&emitter) as Arc<dyn EventEmitter>,
            journal: noop_journal(),
            metadata: Arc::new(NoopMetadataCache),
            locator_sink: Arc::new(NoopSessionLocatorSink),
        });
        let chosen = Uuid::now_v7();
        accepted(
            dispatcher
                .send_message_with(
                    agent.id,
                    "go",
                    vec![],
                    Uuid::now_v7(),
                    factory as Arc<dyn DispatchContextFactory>,
                    OnBusy::Enqueue,
                    SendOptions {
                        message_id: Some(chosen),
                        emit_user_message: false,
                        announce_accepted: false,
                    },
                )
                .await,
        );
        within(
            &emitter,
            "message_failed",
            emitter.wait_for_type("message_failed", 1),
        )
        .await;
        let failed = emitter
            .snapshot()
            .into_iter()
            .find(|(_, v)| event_type(v) == "message_failed")
            .expect("a message_failed");
        assert_eq!(extract_message_id(&failed.1), chosen);
    }

    #[tokio::test]
    async fn a_caller_chosen_message_id_survives_a_queued_cancellation() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let (dispatcher, emitter, agent, factory) =
            setup(MockScenario::CompletesOnSignal(Arc::clone(&gate)));
        enqueue(&dispatcher, &agent, &factory).await;
        within(
            &emitter,
            "turn_start",
            emitter.wait_for_type("turn_start", 1),
        )
        .await;
        let chosen = Uuid::now_v7();
        let send_id = Uuid::now_v7();
        accepted(
            dispatcher
                .send_message_with(
                    agent.id,
                    "queued",
                    vec![],
                    send_id,
                    Arc::clone(&factory) as Arc<dyn DispatchContextFactory>,
                    OnBusy::Enqueue,
                    SendOptions {
                        message_id: Some(chosen),
                        emit_user_message: false,
                        announce_accepted: false,
                    },
                )
                .await,
        );
        dispatcher.cancel_send(send_id, &[agent.id], CancelSource::User);
        within(
            &emitter,
            "message_cancelled",
            emitter.wait_for_type("message_cancelled", 1),
        )
        .await;
        let cancelled = emitter
            .snapshot()
            .into_iter()
            .find(|(_, v)| event_type(v) == "message_cancelled")
            .expect("a message_cancelled");
        assert_eq!(extract_message_id(&cancelled.1), chosen);
        gate.notify_waiters();
    }

    #[tokio::test]
    async fn the_default_options_keep_the_compose_path_unchanged() {
        let (dispatcher, emitter, agent, factory) = setup(MockScenario::Streaming);
        enqueue(&dispatcher, &agent, &factory).await;
        within(
            &emitter,
            "agent_idle",
            emitter.wait_for_type("agent_idle", 1),
        )
        .await;
        assert!(
            !emitter
                .snapshot()
                .iter()
                .any(|(_, v)| event_type(v) == "user_message"),
            "a compose send renders its user turn optimistically; no backend announcement"
        );
        assert!(
            !emitter
                .snapshot()
                .iter()
                .any(|(_, v)| event_type(v) == "send_accepted"),
            "a compose send already has its row; it is not announced at admission"
        );
    }

    async fn announced_send(
        dispatcher: &Dispatcher,
        agent: &AgentRecord,
        factory: &Arc<TestFactory>,
        send_id: Uuid,
        text: &str,
    ) -> MessageId {
        let chosen = Uuid::now_v7();
        accepted(
            dispatcher
                .send_message_with(
                    agent.id,
                    text,
                    vec![],
                    send_id,
                    Arc::clone(factory) as Arc<dyn DispatchContextFactory>,
                    OnBusy::Enqueue,
                    SendOptions {
                        message_id: Some(chosen),
                        emit_user_message: true,
                        announce_accepted: true,
                    },
                )
                .await,
        );
        chosen
    }

    fn position(
        events: &[(String, serde_json::Value)],
        kind: &str,
        message_id: MessageId,
    ) -> usize {
        events
            .iter()
            .position(|(_, v)| event_type(v) == kind && extract_message_id(v) == message_id)
            .unwrap_or_else(|| panic!("no {kind} for {message_id}"))
    }

    #[tokio::test]
    async fn an_announced_send_to_an_idle_agent_is_accepted_before_its_turn_starts() {
        let (dispatcher, emitter, agent, factory) = setup(MockScenario::Streaming);
        let send_id = Uuid::now_v7();
        let message_id = announced_send(&dispatcher, &agent, &factory, send_id, "hello").await;
        within(
            &emitter,
            "agent_idle",
            emitter.wait_for_type("agent_idle", 1),
        )
        .await;
        let events = emitter.snapshot();
        let accepted_at = position(&events, "send_accepted", message_id);
        assert!(accepted_at < position(&events, "turn_start", message_id));
        let payload = &events[accepted_at].1;
        assert_eq!(payload["send_id"], send_id.to_string());
        assert_eq!(payload["text"], "hello");
        assert_eq!(events[accepted_at].0, format!("agent:{}", agent.id));
    }

    #[tokio::test]
    async fn an_announced_send_to_a_busy_agent_is_accepted_while_it_waits() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let (dispatcher, emitter, agent, factory) =
            setup(MockScenario::CompletesOnSignal(Arc::clone(&gate)));
        enqueue(&dispatcher, &agent, &factory).await;
        within(
            &emitter,
            "turn_start",
            emitter.wait_for_type("turn_start", 1),
        )
        .await;
        let message_id =
            announced_send(&dispatcher, &agent, &factory, Uuid::now_v7(), "queued").await;
        within(
            &emitter,
            "send_accepted",
            emitter.wait_for_type("send_accepted", 1),
        )
        .await;
        assert_eq!(
            emitter
                .snapshot()
                .iter()
                .filter(|(_, v)| event_type(v) == "turn_start")
                .count(),
            1,
            "announced while the first turn still runs"
        );
        // A permit, not a wake-up: the first turn may not be parked yet.
        gate.notify_one();
        within(
            &emitter,
            "turn_start",
            emitter.wait_for_type("turn_start", 2),
        )
        .await;
        gate.notify_one();
        let events = emitter.snapshot();
        assert!(
            position(&events, "send_accepted", message_id)
                < position(&events, "turn_start", message_id)
        );
    }
}

/// An agent whose turn ends only when `release` fires, and which has started
/// closing: its slot stays closing until then, so every new item is refused.
/// Returns the release and the shutdown to await after it. The shutdown is
/// polled once here, in this task, which marks the agent closing before its
/// first wait: the closing state does not depend on the scheduler.
async fn closing_agent<'a>(
    dispatcher: &'a Arc<Dispatcher>,
    emitter: &Arc<RecordingEmitter>,
    agent: &AgentRecord,
) -> (
    Arc<tokio::sync::Notify>,
    Pin<Box<dyn Future<Output = bool> + 'a>>,
) {
    let release = Arc::new(tokio::sync::Notify::new());
    let running = TestFactory::new(
        MockScenario::CompletesOnSignal(Arc::clone(&release)),
        agent.clone(),
        Arc::clone(emitter),
        noop_journal(),
    );
    dispatcher
        .send_message(
            agent.id,
            "running",
            vec![],
            Uuid::now_v7(),
            running,
            OnBusy::Enqueue,
        )
        .await;
    within(
        emitter,
        "turn_start",
        emitter.wait_for_type("turn_start", 1),
    )
    .await;
    let mut shutdown: Pin<Box<dyn Future<Output = bool> + 'a>> =
        Box::pin(dispatcher.shutdown_agent(agent.id, CancelSource::Shutdown));
    assert!(
        futures::poll!(shutdown.as_mut()).is_pending(),
        "shutdown waits for the running turn"
    );
    (release, shutdown)
}

/// An item refused at enqueue because its agent is closing is announced first
/// when it asked to be, so the window holds the entry the failure resolves
/// against; an item that did not ask is only failed.
#[tokio::test]
async fn an_item_refused_at_enqueue_is_announced_before_it_fails_when_it_asked_to_be() {
    let dispatcher = Arc::new(Dispatcher::new());
    let emitter = Arc::new(RecordingEmitter::new());
    let agent = agent_record();
    let (release, shutdown) = closing_agent(&dispatcher, &emitter, &agent).await;

    let factory: Arc<dyn DispatchContextFactory> = TestFactory::new(
        MockScenario::Streaming,
        agent.clone(),
        Arc::clone(&emitter),
        noop_journal(),
    );
    let announced_message = Uuid::now_v7();
    let announced_send = Uuid::now_v7();
    dispatcher
        .send_message_with(
            agent.id,
            "announced",
            vec![],
            announced_send,
            Arc::clone(&factory),
            OnBusy::Enqueue,
            SendOptions {
                message_id: Some(announced_message),
                emit_user_message: true,
                announce_accepted: true,
            },
        )
        .await;
    let compaction_message = Uuid::now_v7();
    dispatcher.compact_agent_with(
        agent.id,
        Uuid::now_v7(),
        &factory,
        CompactOptions {
            message_id: Some(compaction_message),
            announce_accepted: true,
        },
    );
    let silent_message = accepted(
        dispatcher
            .send_message(
                agent.id,
                "silent",
                vec![],
                Uuid::now_v7(),
                Arc::clone(&factory),
                OnBusy::Enqueue,
            )
            .await,
    );
    within(
        &emitter,
        "three refusals",
        emitter.wait_for_type("message_failed", 3),
    )
    .await;

    let events = emitter.snapshot();
    let position = |ty: &str, message_id: MessageId| {
        events
            .iter()
            .position(|(_, e)| event_type(e) == ty && extract_message_id(e) == message_id)
    };
    for (message_id, kind) in [
        (announced_message, serde_json::Value::Null),
        (compaction_message, serde_json::json!("compaction")),
    ] {
        let announced = position("send_accepted", message_id).expect("announced");
        let failed = position("message_failed", message_id).expect("failed");
        assert!(announced < failed, "announced before it failed");
        assert_eq!(events[announced].1["kind"], kind);
        assert_eq!(events[failed].1["error"], "agent is shutting down");
    }
    assert_eq!(
        events[position("send_accepted", announced_message).unwrap()].1["send_id"],
        serde_json::json!(announced_send)
    );
    assert!(
        position("send_accepted", silent_message).is_none(),
        "an item that did not ask is only failed"
    );
    assert!(position("message_failed", silent_message).is_some());
    assert_eq!(count_type(&events, "send_accepted"), 2);

    release.notify_one();
    shutdown.await;
}

/// Removing an agent for good: its slot is held closed through the record's
/// deletion and then marked removed, so nothing can start it again; a failed
/// deletion or an abandoned removal leaves it usable.
mod removal {
    use super::*;

    fn setup(
        scenario: MockScenario,
    ) -> (
        Arc<Dispatcher>,
        Arc<RecordingEmitter>,
        AgentRecord,
        Arc<dyn DispatchContextFactory>,
    ) {
        let dispatcher = Arc::new(Dispatcher::new());
        let emitter = Arc::new(RecordingEmitter::new());
        let agent = agent_record();
        let factory: Arc<dyn DispatchContextFactory> = TestFactory::new(
            scenario,
            agent.clone(),
            Arc::clone(&emitter),
            noop_journal(),
        );
        (dispatcher, emitter, agent, factory)
    }

    async fn send(
        dispatcher: &Dispatcher,
        agent: &AgentRecord,
        factory: &Arc<dyn DispatchContextFactory>,
        on_busy: OnBusy,
    ) -> SendOutcome {
        dispatcher
            .send_message(
                agent.id,
                "go",
                vec![],
                Uuid::now_v7(),
                Arc::clone(factory),
                on_busy,
            )
            .await
    }

    /// An agent whose turn has ended but whose stream stays open until `hold`
    /// fires, as Codex's does while it reads its rollout: a shutdown waits for
    /// it, though the agent would accept a send.
    async fn draining(
        dispatcher: &Dispatcher,
        emitter: &RecordingEmitter,
        agent: &AgentRecord,
        factory: &Arc<dyn DispatchContextFactory>,
    ) {
        accepted(send(dispatcher, agent, factory, OnBusy::Enqueue).await);
        within(emitter, "turn_end", emitter.wait_for_type("turn_end", 1)).await;
        assert!(dispatcher.accepts_now(agent.id).await, "idle in its drain");
    }

    #[tokio::test]
    async fn a_removed_agent_is_never_started_again() {
        let (dispatcher, emitter, agent, factory) = setup(MockScenario::Streaming);
        accepted(send(&dispatcher, &agent, &factory, OnBusy::Enqueue).await);
        within(
            &emitter,
            "agent_idle",
            emitter.wait_for_type("agent_idle", 1),
        )
        .await;

        let answer = dispatcher
            .remove_agent(agent.id, CancelSource::Shutdown, || (true, "deleted"))
            .await;
        assert_eq!(answer, "deleted", "the deletion's own result comes back");

        assert!(matches!(
            send(&dispatcher, &agent, &factory, OnBusy::FailFast).await,
            SendOutcome::Busy
        ));
        send(&dispatcher, &agent, &factory, OnBusy::Enqueue).await;
        within(
            &emitter,
            "the queued send's refusal",
            emitter.wait_for(|events| {
                events.iter().any(|(_, e)| {
                    event_type(e) == "message_failed" && e["error"] == "agent was removed"
                })
            }),
        )
        .await;
        assert_eq!(
            count_type(&emitter.snapshot(), "turn_start"),
            1,
            "no send started the agent again"
        );
        assert!(!dispatcher.accepts_now(agent.id).await);
        assert_eq!(dispatcher.agent_slot_count(), 0, "no actor is kept alive");
    }

    #[tokio::test]
    async fn an_agent_with_no_actor_is_marked_removed_too() {
        let (dispatcher, emitter, agent, factory) = setup(MockScenario::Streaming);
        dispatcher
            .remove_agent(agent.id, CancelSource::Shutdown, || (true, ()))
            .await;
        assert!(matches!(
            send(&dispatcher, &agent, &factory, OnBusy::FailFast).await,
            SendOutcome::Busy
        ));
        assert_eq!(count_type(&emitter.snapshot(), "turn_start"), 0);
    }

    #[tokio::test]
    async fn a_failed_deletion_leaves_the_agent_usable() {
        let (dispatcher, emitter, agent, factory) = setup(MockScenario::Streaming);
        accepted(send(&dispatcher, &agent, &factory, OnBusy::Enqueue).await);
        within(
            &emitter,
            "agent_idle",
            emitter.wait_for_type("agent_idle", 1),
        )
        .await;

        dispatcher
            .remove_agent(agent.id, CancelSource::Shutdown, || (false, ()))
            .await;

        accepted(send(&dispatcher, &agent, &factory, OnBusy::FailFast).await);
        within(
            &emitter,
            "a second turn",
            emitter.wait_for_type("turn_start", 2),
        )
        .await;
    }

    #[tokio::test]
    async fn a_removal_abandoned_mid_shutdown_deletes_nothing_and_frees_the_agent() {
        let hold = Arc::new(tokio::sync::Notify::new());
        let (dispatcher, emitter, agent, factory) =
            setup(MockScenario::CompletesThenHolds(Arc::clone(&hold)));
        draining(&dispatcher, &emitter, &agent, &factory).await;

        let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let deleted = Arc::clone(&deleted);
            let mut removal =
                Box::pin(
                    dispatcher.remove_agent(agent.id, CancelSource::Shutdown, move || {
                        deleted.store(true, std::sync::atomic::Ordering::SeqCst);
                        (true, ())
                    }),
                );
            assert!(
                futures::poll!(removal.as_mut()).is_pending(),
                "the removal waits for the drain"
            );
            assert!(
                !dispatcher.accepts_now(agent.id).await,
                "the agent is closing"
            );
            // The caller goes away here.
        }
        hold.notify_waiters();

        let started = tokio::time::Instant::now();
        while !dispatcher.accepts_now(agent.id).await {
            assert!(started.elapsed() < WAIT, "the slot was never cleared");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            !deleted.load(std::sync::atomic::Ordering::SeqCst),
            "an abandoned removal deletes nothing"
        );
        accepted(send(&dispatcher, &agent, &factory, OnBusy::FailFast).await);
    }

    #[tokio::test]
    async fn a_shutdown_abandoned_mid_drain_still_clears_its_slot() {
        let hold = Arc::new(tokio::sync::Notify::new());
        let (dispatcher, emitter, agent, factory) =
            setup(MockScenario::CompletesThenHolds(Arc::clone(&hold)));
        draining(&dispatcher, &emitter, &agent, &factory).await;

        {
            let mut shutdown =
                Box::pin(dispatcher.shutdown_agent(agent.id, CancelSource::Shutdown));
            assert!(futures::poll!(shutdown.as_mut()).is_pending());
        }
        hold.notify_waiters();

        let started = tokio::time::Instant::now();
        while !dispatcher.accepts_now(agent.id).await {
            assert!(started.elapsed() < WAIT, "the slot stayed closing");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(dispatcher.agent_slot_count(), 0);
    }

    #[tokio::test]
    async fn a_removal_overlapping_a_shutdown_stays_removed_after_it() {
        let hold = Arc::new(tokio::sync::Notify::new());
        let (dispatcher, emitter, agent, factory) =
            setup(MockScenario::CompletesThenHolds(Arc::clone(&hold)));
        draining(&dispatcher, &emitter, &agent, &factory).await;

        let mut shutdown = Box::pin(dispatcher.shutdown_agent(agent.id, CancelSource::Shutdown));
        assert!(futures::poll!(shutdown.as_mut()).is_pending());
        // Another caller removes the agent while the shutdown drains: the
        // record goes at once, and the agent is marked removed.
        dispatcher
            .remove_agent(agent.id, CancelSource::Shutdown, || (true, ()))
            .await;
        hold.notify_waiters();
        tokio::time::timeout(WAIT, shutdown)
            .await
            .expect("the shutdown finishes");

        assert!(
            matches!(
                send(&dispatcher, &agent, &factory, OnBusy::FailFast).await,
                SendOutcome::Busy
            ),
            "the shutdown's own clearing did not undo the removal"
        );
        assert_eq!(count_type(&emitter.snapshot(), "turn_start"), 1);
    }

    #[tokio::test]
    async fn a_failed_removal_overlapping_a_shutdown_leaves_the_agent_blocked() {
        // Deliberate: a removal that joined another shutdown cannot know
        // whether a further removal still counts on its flag, so a failure
        // never takes it back. The agent refuses sends until the app restarts.
        let hold = Arc::new(tokio::sync::Notify::new());
        let (dispatcher, emitter, agent, factory) =
            setup(MockScenario::CompletesThenHolds(Arc::clone(&hold)));
        draining(&dispatcher, &emitter, &agent, &factory).await;

        let mut shutdown = Box::pin(dispatcher.shutdown_agent(agent.id, CancelSource::Shutdown));
        assert!(futures::poll!(shutdown.as_mut()).is_pending());
        dispatcher
            .remove_agent(agent.id, CancelSource::Shutdown, || (false, ()))
            .await;
        assert!(
            !dispatcher.accepts_now(agent.id).await,
            "still closing: the drain has not finished"
        );
        hold.notify_waiters();
        let reusable = tokio::time::timeout(WAIT, shutdown)
            .await
            .expect("the shutdown finishes");
        assert!(!reusable, "the failed removal still blocks new turns");
        assert!(matches!(
            send(&dispatcher, &agent, &factory, OnBusy::FailFast).await,
            SendOutcome::Busy
        ));
        assert_eq!(count_type(&emitter.snapshot(), "turn_start"), 1);
    }

    #[tokio::test]
    async fn a_removal_failing_while_another_still_deletes_does_not_reopen_the_agent() {
        use futures::FutureExt as _;

        let hold = Arc::new(tokio::sync::Notify::new());
        let (dispatcher, emitter, agent, factory) =
            setup(MockScenario::CompletesThenHolds(Arc::clone(&hold)));
        draining(&dispatcher, &emitter, &agent, &factory).await;
        let mut shutdown = Box::pin(dispatcher.shutdown_agent(agent.id, CancelSource::Shutdown));
        assert!(futures::poll!(shutdown.as_mut()).is_pending());

        // A removal joins the shutdown and is still deleting, on another
        // thread, when everything below happens.
        let (claimed, on_claim) = std::sync::mpsc::channel::<()>();
        let (finish, finishing) = std::sync::mpsc::channel::<()>();
        let slow = {
            let dispatcher = Arc::clone(&dispatcher);
            let agent_id = agent.id;
            std::thread::spawn(move || {
                dispatcher
                    .remove_agent(agent_id, CancelSource::Shutdown, move || {
                        claimed.send(()).unwrap();
                        finishing.recv().unwrap();
                        (true, ())
                    })
                    .now_or_never()
                    .expect("a joined removal does not wait");
            })
        };
        on_claim.recv().unwrap();

        // The shutdown's actor stops, so the flagged slot turns removed; then
        // a second removal fails.
        hold.notify_waiters();
        tokio::time::timeout(WAIT, shutdown)
            .await
            .expect("the shutdown finishes");
        dispatcher
            .remove_agent(agent.id, CancelSource::Shutdown, || (false, ()))
            .await;
        assert!(
            matches!(
                send(&dispatcher, &agent, &factory, OnBusy::FailFast).await,
                SendOutcome::Busy
            ),
            "the failure did not reopen the agent under the deletion still running"
        );

        finish.send(()).unwrap();
        slow.join().unwrap();
        assert!(matches!(
            send(&dispatcher, &agent, &factory, OnBusy::FailFast).await,
            SendOutcome::Busy
        ));
        assert_eq!(count_type(&emitter.snapshot(), "turn_start"), 1);
    }

    /// One removal closes an agent whose actor has stopped; inside its
    /// deletion, a second removal joins and settles first. A send between the
    /// two outcomes must be refused, and the agent ends removed when either
    /// deletion succeeded.
    async fn two_removals(first_deletes: bool, second_deletes: bool) {
        use futures::FutureExt as _;

        let (dispatcher, emitter, agent, factory) = setup(MockScenario::Streaming);
        accepted(send(&dispatcher, &agent, &factory, OnBusy::Enqueue).await);
        within(
            &emitter,
            "agent_idle",
            emitter.wait_for_type("agent_idle", 1),
        )
        .await;

        dispatcher
            .remove_agent(agent.id, CancelSource::Shutdown, || {
                // A joined removal never waits, so it settles here and now.
                dispatcher
                    .remove_agent(agent.id, CancelSource::Shutdown, || (second_deletes, ()))
                    .now_or_never()
                    .expect("a joined removal does not wait");
                let refused = dispatcher
                    .send_message(
                        agent.id,
                        "between",
                        vec![],
                        Uuid::now_v7(),
                        Arc::clone(&factory),
                        OnBusy::FailFast,
                    )
                    .now_or_never();
                assert!(
                    matches!(refused, Some(SendOutcome::Busy)),
                    "a send between the two outcomes is refused, not admitted"
                );
                (first_deletes, ())
            })
            .await;

        assert!(matches!(
            send(&dispatcher, &agent, &factory, OnBusy::FailFast).await,
            SendOutcome::Busy
        ));
        assert_eq!(
            count_type(&emitter.snapshot(), "turn_start"),
            1,
            "nothing started the agent again"
        );
    }

    #[tokio::test]
    async fn a_joined_removal_failing_inside_the_closing_ones_deletion_keeps_the_agent_closed() {
        two_removals(true, false).await;
    }

    #[tokio::test]
    async fn a_closing_removal_failing_after_a_joined_one_deleted_leaves_the_agent_removed() {
        two_removals(false, true).await;
    }
}

/// An actor whose command channel closes mid-turn (the dispatcher dropped)
/// stops polling it rather than spinning on its `None`. Under a paused clock a
/// spinning task keeps the runtime busy, so time never advances and the sleep
/// below never ends; the real-time limit on the thread turns that hang into a
/// failure.
#[test]
fn an_actor_whose_channel_closes_mid_turn_does_not_spin() {
    let (finished, finish) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let hold = Arc::new(tokio::sync::Notify::new());
            let dispatcher = Arc::new(Dispatcher::new());
            let emitter = Arc::new(RecordingEmitter::new());
            let agent = agent_record();
            let factory: Arc<dyn DispatchContextFactory> = TestFactory::new(
                MockScenario::CompletesThenHolds(Arc::clone(&hold)),
                agent.clone(),
                Arc::clone(&emitter),
                noop_journal(),
            );
            accepted(
                dispatcher
                    .send_message(
                        agent.id,
                        "go",
                        vec![],
                        Uuid::now_v7(),
                        factory,
                        OnBusy::Enqueue,
                    )
                    .await,
            );
            within(&emitter, "turn_end", emitter.wait_for_type("turn_end", 1)).await;
            // The stream is still open (post-terminal drain); dropping the
            // dispatcher drops the actor's only sender.
            drop(dispatcher);
            tokio::time::sleep(Duration::from_secs(1)).await;
            hold.notify_waiters();
        });
        let _ = finished.send(());
    });
    finish
        .recv_timeout(Duration::from_secs(20))
        .expect("the actor spun on its closed command channel");
}

#[tokio::test]
async fn a_cancel_waiting_as_a_turn_ends_stops_the_next_queued_message_before_it_starts() {
    let mut agent = queued_behind_a_turn().await;
    agent.end_first_turn();
    agent
        .dispatcher
        .cancel_send(agent.queued_send(), &[agent.agent.id], CancelSource::User);

    within(
        &agent.emitter,
        "agent_idle",
        agent.emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert_eq!(
        *agent.prompts.lock().unwrap(),
        vec!["first".to_owned()],
        "the cancelled message never reached the harness"
    );
    let events = agent.emitter.snapshot();
    assert_eq!(count_type(&events, "message_cancelled"), 1);
    assert_eq!(
        count_type(&events, "turn_start"),
        1,
        "only the first turn started"
    );
}

#[tokio::test]
async fn a_removal_waiting_as_a_turn_ends_takes_the_queued_message_back_before_it_starts() {
    let mut agent = queued_behind_a_turn().await;
    agent.end_first_turn();
    let mut removal = Box::pin(
        agent
            .dispatcher
            .remove_queued_message(agent.agent.id, agent.queued_message()),
    );
    // The first poll sends the removal to the actor, which has not run yet.
    assert!(futures::poll!(removal.as_mut()).is_pending());

    let removed = removal
        .await
        .expect("the message was still queued when the removal was read");
    assert_eq!(removed.prompt, "second");
    within(
        &agent.emitter,
        "agent_idle",
        agent.emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert_eq!(*agent.prompts.lock().unwrap(), vec!["first".to_owned()]);
}

#[tokio::test]
async fn a_fail_fast_send_waiting_as_a_turn_ends_is_refused_while_work_is_queued() {
    let mut agent = queued_behind_a_turn().await;
    agent.end_first_turn();
    let mut offer = Box::pin(agent.dispatcher.send_message(
        agent.agent.id,
        "third",
        vec![],
        Uuid::now_v7(),
        Arc::clone(&agent.factory) as Arc<dyn DispatchContextFactory>,
        OnBusy::FailFast,
    ));
    // The first poll sends the offer to the actor, which has not run yet.
    assert!(futures::poll!(offer.as_mut()).is_pending());

    assert_eq!(
        offer.await,
        SendOutcome::Busy,
        "a queued message is still waiting, so the agent is busy"
    );
    within(
        &agent.emitter,
        "agent_idle",
        agent.emitter.wait_for_type("agent_idle", 1),
    )
    .await;
    assert_eq!(
        *agent.prompts.lock().unwrap(),
        vec!["first".to_owned(), "second".to_owned()],
        "the queued message ran and the refused one never did"
    );
}

#[tokio::test]
async fn an_ordinary_send_waiting_as_a_turn_ends_queues_behind_the_waiting_message() {
    let mut agent = queued_behind_a_turn().await;
    agent.end_first_turn();
    let mut send = Box::pin(agent.dispatcher.send_message(
        agent.agent.id,
        "third",
        vec![],
        Uuid::now_v7(),
        Arc::clone(&agent.factory) as Arc<dyn DispatchContextFactory>,
        OnBusy::Enqueue,
    ));
    // An ordinary send hands its message to the actor and returns at once,
    // without waiting for the actor: the first poll finishes it, before the
    // actor has run.
    assert!(matches!(
        futures::poll!(send.as_mut()),
        std::task::Poll::Ready(SendOutcome::Accepted(_))
    ));

    agent.until_idle().await;
    assert_eq!(
        agent.prompts(),
        vec!["first".to_owned(), "second".to_owned(), "third".to_owned()],
        "admitted behind the message already waiting, in order, none lost"
    );
    assert_eq!(
        turn_outcomes(&agent.emitter.snapshot()),
        vec!["completed"; 3]
    );
}

#[tokio::test]
async fn a_stop_waiting_as_a_reply_ends_leaves_the_next_queued_message_alone() {
    let mut agent = a_turn_with(Behind::HeldMessage).await;
    agent.end_first_turn();
    // The stop button on the first reply, pressed as that reply ended.
    agent.dispatcher.cancel(agent.agent.id, CancelSource::User);

    agent.end_second_turn().await;
    agent.until_idle().await;
    assert_eq!(
        agent.prompts(),
        vec!["first".to_owned(), "second".to_owned()]
    );
    let events = agent.emitter.snapshot();
    assert_eq!(
        turn_outcomes(&events),
        vec!["completed"; 2],
        "the stop was for the reply that had ended; the next message runs to its end"
    );
    assert_eq!(count_type(&events, "message_cancelled"), 0);
}

#[tokio::test]
async fn stop_agent_waiting_as_a_turn_ends_drops_the_next_message_unstarted() {
    let mut agent = queued_behind_a_turn().await;
    agent.end_first_turn();
    agent
        .dispatcher
        .cancel_agent(agent.agent.id, CancelSource::User);

    agent.until_idle().await;
    assert_eq!(
        agent.prompts(),
        vec!["first".to_owned()],
        "the next message never reached the harness"
    );
    let events = agent.emitter.snapshot();
    assert_eq!(count_type(&events, "message_cancelled"), 1);
    assert_eq!(count_type(&events, "turn_start"), 1);
}

#[tokio::test]
async fn a_fail_fast_send_waiting_as_a_turn_ends_with_nothing_queued_is_accepted() {
    let mut agent = a_turn_with(Behind::Nothing).await;
    agent.end_first_turn();
    let mut offer = Box::pin(agent.dispatcher.send_message(
        agent.agent.id,
        "next",
        vec![],
        Uuid::now_v7(),
        Arc::clone(&agent.factory) as Arc<dyn DispatchContextFactory>,
        OnBusy::FailFast,
    ));
    // The first poll sends the offer to the actor, which has not run yet.
    assert!(futures::poll!(offer.as_mut()).is_pending());

    accepted(offer.await);
    agent.until_idle().await;
    assert_eq!(
        agent.prompts(),
        vec!["first".to_owned(), "next".to_owned()],
        "the agent is free once its turn ends and nothing waits, so the offer runs"
    );
}

#[tokio::test]
async fn a_forward_waiting_as_a_turn_ends_answers_idle_without_waiting_on_the_next_turn() {
    let mut agent = a_turn_with(Behind::HeldMessage).await;
    agent.end_first_turn();
    let mut wait = Box::pin(agent.dispatcher.wait_for_current_turn(agent.agent.id));
    // The first poll sends the wait to the actor, which has not run yet.
    assert!(futures::poll!(wait.as_mut()).is_pending());

    // "second" is held running until the test ends it, so a wait bound to
    // its turn would not answer here.
    let answer = tokio::time::timeout(WAIT, wait)
        .await
        .expect("the wait answered without waiting on the next queued turn");
    assert!(
        matches!(answer, CurrentTurnWait::Idle),
        "no turn was running when it asked: read the latest completed answer"
    );
    agent.end_second_turn().await;
    agent.until_idle().await;
}

#[tokio::test]
async fn shutdown_waiting_as_a_turn_ends_fails_the_next_message_unstarted() {
    let mut agent = queued_behind_a_turn().await;
    agent.end_first_turn();
    let mut shutdown = Box::pin(
        agent
            .dispatcher
            .shutdown_agent(agent.agent.id, CancelSource::Shutdown),
    );
    // The first poll sends the shutdown to the actor, which has not run yet.
    assert!(futures::poll!(shutdown.as_mut()).is_pending());

    assert!(
        tokio::time::timeout(WAIT, shutdown).await.is_ok(),
        "the shutdown finished"
    );
    assert_eq!(
        agent.prompts(),
        vec!["first".to_owned()],
        "the next message never reached the harness"
    );
    let events = agent.emitter.snapshot();
    assert_eq!(
        count_type(&events, "message_failed"),
        1,
        "the queued message is failed, as a shutdown fails every queued message"
    );
    assert_eq!(count_type(&events, "turn_start"), 1);
}

#[tokio::test]
async fn whether_an_agent_is_free_as_a_turn_ends_counts_its_queued_message() {
    let mut agent = queued_behind_a_turn().await;
    agent.end_first_turn();
    let mut busy = Box::pin(agent.dispatcher.accepts_now(agent.agent.id));
    assert!(futures::poll!(busy.as_mut()).is_pending());
    assert!(
        !busy.await,
        "a message is still waiting when it asked, so the agent is not free"
    );
    agent.until_idle().await;

    let mut alone = a_turn_with(Behind::Nothing).await;
    alone.end_first_turn();
    let mut free = Box::pin(alone.dispatcher.accepts_now(alone.agent.id));
    assert!(futures::poll!(free.as_mut()).is_pending());
    assert!(
        free.await,
        "nothing waits behind the ended turn, so it is free"
    );
}
