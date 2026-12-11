//! What the accounts' limits look like to an orchestrator: `get_usage`.
//!
//! Claude reports limits with replies. Codex and Antigravity have account
//! commands independent of turns. Each shares one in-flight read among MCP
//! callers and retains its result in memory, separate from the window store.
//!
//! Reports interpret vendor fields at read time, dropping expired windows.
//! The window and MCP use the same reading fixtures to check those rules.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use switchboard_harness::CodexAccountUsage;
use switchboard_harness::antigravity::account_usage::AntigravityAccountUsage;
use switchboard_harness::antigravity::model_catalog::id_for_display_name;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::error::AppError;
use crate::harness_usage::HarnessUsage;
use crate::ops::handle::AppStateHandle;
use crate::state::{AppState, lock};

/// One caller budget for both readers, including startup. The launch-time
/// PATH wait and subprocess teardown can outlast it, inside the reader task.
pub const ACCOUNT_READ_BUDGET: Duration = Duration::from_secs(45);

/// A more recent reading or completed attempt suppresses another read.
const FRESH_FOR: chrono::Duration = chrono::Duration::seconds(60);

/// Claude's limit windows, in the meter's order, with each key's scope and
/// the model family the key itself names. Keys outside this list are not
/// Claude Code limits on any plan we can probe and are dropped, as the meter
/// drops them.
const CLAUDE_WINDOWS: &[(&str, Scope, Option<&str>)] = &[
    ("five_hour", Scope::Account, None),
    ("seven_day", Scope::Account, None),
    ("seven_day_overage_included", Scope::Model, None),
    ("seven_day_opus", Scope::Model, Some("opus")),
    ("seven_day_sonnet", Scope::Model, Some("sonnet")),
];

/// One harness account's limits.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HarnessUsageReport {
    pub harness: String,
    /// Dates the whole reading for Codex and Antigravity, or the newest
    /// individual window reading for Claude.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<DateTime<Utc>>,
    /// Codex's own statement of whether included usage may be drawn on now:
    /// an observed fact, not permission to incur charges.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ordinary_usage_allowed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub windows: Vec<UsageWindowReport>,
}

/// Whom a window's allowance governs.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Ordinary work on any model.
    Account,
    /// A reserve for one model or a set of models; its headroom is not the
    /// allowance that governs ordinary work.
    Model,
    /// Ordinary work on the models listed for this pool.
    ModelPool,
}

/// One limit window.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UsageWindowReport {
    pub key: String,
    pub scope: Scope,
    /// The model id this reserve covers, or the comma-separated ids of a pool's
    /// models, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 0 to 1, used.
    pub used_fraction: f64,
    /// `null` when there is no usable reset time.
    pub resets_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_minutes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<DateTime<Utc>>,
    /// Claude: whether the reading that delivered this window was a paid
    /// overage turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_using_overage: Option<bool>,
    /// Codex: the limit's credits block, as it arrived.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credits: Option<Value>,
}

pub type ReadFuture<T> = Pin<Box<dyn Future<Output = Option<T>> + Send>>;
type ReadFn<T> = dyn Fn(Arc<dyn AppStateHandle>) -> ReadFuture<T> + Send + Sync;
type Reading<T> = (T, DateTime<Utc>);

#[cfg(test)]
type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

struct ReaderInner<T> {
    latest: Option<Reading<T>>,
    /// When the last read ended, whatever it returned.
    last_attempt_at: Option<DateTime<Utc>>,
    /// The read in flight: `true` once it has finished.
    in_flight: Option<watch::Sender<bool>>,
}

/// MCP's account read for one harness. It never writes the window's store.
pub struct AccountUsageReader<T> {
    read: Mutex<Arc<ReadFn<T>>>,
    inner: Mutex<ReaderInner<T>>,
    #[cfg(test)]
    clock: Mutex<Option<Clock>>,
}

impl<T: Clone + Send + 'static> AccountUsageReader<T> {
    #[must_use]
    pub fn new(read: Arc<ReadFn<T>>) -> Self {
        Self {
            read: Mutex::new(read),
            inner: Mutex::new(ReaderInner {
                latest: None,
                last_attempt_at: None,
                in_flight: None,
            }),
            #[cfg(test)]
            clock: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub fn set_read(&self, read: Arc<ReadFn<T>>) {
        *lock(&self.read) = read;
    }

    #[cfg(test)]
    pub fn set_clock(&self, clock: Clock) {
        *lock(&self.clock) = Some(clock);
    }

    #[cfg_attr(not(test), allow(clippy::unused_self))] // The test clock reads `self`.
    fn now(&self) -> DateTime<Utc> {
        #[cfg(test)]
        if let Some(clock) = lock(&self.clock).as_ref() {
            return clock();
        }
        Utc::now()
    }

    #[must_use]
    pub fn latest(&self) -> Option<Reading<T>> {
        lock(&self.inner).latest.clone()
    }

    /// Return a receiver only if a read needs to start or be joined. The
    /// spawned task owns the read even if all callers stop waiting.
    fn start_or_join(
        self: &Arc<Self>,
        handle: Arc<dyn AppStateHandle>,
        stored_at: Option<DateTime<Utc>>,
    ) -> Option<watch::Receiver<bool>> {
        let mut inner = lock(&self.inner);
        let newest = [
            stored_at,
            inner.latest.as_ref().map(|(_, at)| *at),
            inner.last_attempt_at,
        ]
        .into_iter()
        .flatten()
        .max();
        if newest.is_some_and(|at| self.now() - at < FRESH_FOR) {
            return None;
        }
        if let Some(done) = &inner.in_flight {
            return Some(done.subscribe());
        }

        let (done, receiver) = watch::channel(false);
        inner.in_flight = Some(done.clone());
        let read = Arc::clone(&*lock(&self.read));
        let reader = Arc::clone(self);
        tokio::spawn(async move {
            let result = read(handle).await;
            let mut inner = lock(&reader.inner);
            let ended = reader.now();
            inner.last_attempt_at = Some(ended);
            if let Some(usage) = result {
                inner.latest = Some((usage, ended));
            }
            inner.in_flight = None;
            drop(inner);
            done.send_replace(true);
        });
        Some(receiver)
    }

    #[cfg(test)]
    async fn reading(
        self: &Arc<Self>,
        handle: Arc<dyn AppStateHandle>,
        stored_at: Option<DateTime<Utc>>,
        budget: Duration,
        cancel: &CancellationToken,
    ) -> Option<Reading<T>> {
        let pending = self.start_or_join(handle, stored_at);
        tokio::select! {
            () = cancel.cancelled() => {}
            _ = tokio::time::timeout(budget, wait_for_read(pending)) => {}
        }
        self.latest()
    }
}

async fn wait_for_read(pending: Option<watch::Receiver<bool>>) {
    if let Some(mut done) = pending {
        let _ = done.wait_for(|done| *done).await;
    }
}

/// Refresh both account readers under one deadline and report what is held.
pub async fn get_usage(
    handle: Arc<dyn AppStateHandle>,
    budget: Duration,
    cancel: &CancellationToken,
) -> Result<Vec<HarnessUsageReport>, AppError> {
    let deadline = tokio::time::Instant::now() + budget;
    let state = handle.app_state();
    let (codex_at, antigravity_at) = {
        let stored = lock(&state.harness_usage);
        (
            stored_at(&stored, "codex"),
            stored_at(&stored, "antigravity"),
        )
    };
    let codex = state
        .codex_usage_reader
        .start_or_join(Arc::clone(&handle), codex_at);
    let antigravity = state
        .antigravity_usage_reader
        .start_or_join(Arc::clone(&handle), antigravity_at);
    let finished = async {
        tokio::join!(wait_for_read(codex), wait_for_read(antigravity));
    };
    tokio::select! {
        () = cancel.cancelled() => {}
        _ = tokio::time::timeout_at(deadline, finished) => {}
    }
    // The window may have saved a fresher reading while either CLI was running.
    Ok(latest_usage(state))
}

/// Finished waits report what is held without starting either account read.
/// They omit the verbose credit blocks and window durations.
#[must_use]
pub fn stored_usage(state: &AppState) -> Vec<HarnessUsageReport> {
    let mut reports = latest_usage(state);
    for window in reports.iter_mut().flat_map(|r| r.windows.iter_mut()) {
        window.credits = None;
        window.duration_minutes = None;
    }
    reports
}

fn latest_usage(state: &AppState) -> Vec<HarnessUsageReport> {
    let stored = lock(&state.harness_usage).clone();
    let codex = state.codex_usage_reader.latest();
    let antigravity = state.antigravity_usage_reader.latest();
    report(&stored, codex.as_ref(), antigravity.as_ref(), Utc::now())
}

fn stored_at(stored: &HarnessUsage, harness: &str) -> Option<DateTime<Utc>> {
    stored
        .harnesses
        .get(harness)?
        .get("observed_at")
        .and_then(parse_instant)
}

fn report(
    stored: &HarnessUsage,
    codex: Option<&Reading<CodexAccountUsage>>,
    antigravity: Option<&Reading<AntigravityAccountUsage>>,
    now: DateTime<Utc>,
) -> Vec<HarnessUsageReport> {
    [
        stored
            .harnesses
            .get("claude_code")
            .and_then(|reading| claude_report(reading, now)),
        newest_report(stored, "codex", codex, |payload, at| {
            codex_report(payload, at, now)
        }),
        newest_report(stored, "antigravity", antigravity, |payload, at| {
            antigravity_report(payload, at, now)
        }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn newest_report<T: Serialize>(
    stored: &HarnessUsage,
    harness: &str,
    fresh: Option<&Reading<T>>,
    interpret: impl FnOnce(&Value, Option<DateTime<Utc>>) -> Option<HarnessUsageReport>,
) -> Option<HarnessUsageReport> {
    let at = stored_at(stored, harness);
    if let Some((usage, fresh_at)) = fresh
        && at.is_none_or(|at| *fresh_at > at)
    {
        return interpret(&serde_json::to_value(usage).ok()?, Some(*fresh_at));
    }
    interpret(stored.harnesses.get(harness)?.get("payload")?, at)
}

fn claude_report(reading: &Value, now: DateTime<Utc>) -> Option<HarnessUsageReport> {
    let held = reading.get("windows")?.as_object()?;
    let mut windows = Vec::new();
    for (key, scope, named_model) in CLAUDE_WINDOWS {
        let Some(window) = held.get(*key).and_then(Value::as_object) else {
            continue;
        };
        let Some(vendor) = window.get("window").and_then(Value::as_object) else {
            continue;
        };
        let Some(utilization) = vendor.get("utilization").and_then(Value::as_f64) else {
            continue;
        };
        if !(0.0..=1.0).contains(&utilization) {
            continue;
        }
        // Dropped without a reset rather than kept with `null`, unlike Codex:
        // the store never prunes, so a window held without one could never be
        // retired.
        let Some(resets_at) = vendor.get("resetsAt").and_then(instant_from_seconds) else {
            continue;
        };
        if resets_at <= now {
            continue;
        }
        let model = match *key {
            "seven_day_overage_included" => window
                .get("model")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .map(str::to_owned),
            _ => named_model.map(str::to_owned),
        };
        windows.push(UsageWindowReport {
            key: (*key).to_owned(),
            scope: *scope,
            model,
            used_fraction: utilization,
            resets_at: Some(resets_at),
            duration_minutes: None,
            observed_at: window.get("observed_at").and_then(parse_instant),
            is_using_overage: window.get("is_using_overage").and_then(Value::as_bool),
            credits: None,
        });
    }
    Some(HarnessUsageReport {
        harness: "claude_code".to_owned(),
        observed_at: reading.get("observed_at").and_then(parse_instant),
        ordinary_usage_allowed: None,
        plan: None,
        windows,
    })
}

fn codex_report(
    payload: &Value,
    observed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<HarnessUsageReport> {
    let payload = payload.as_object()?;
    let buckets = payload.get("rateLimitsByLimitId")?.as_object()?;
    let mut windows = Vec::new();
    let mut plan = None;
    for (limit_id, bucket) in buckets {
        let Some(bucket) = bucket.as_object() else {
            continue;
        };
        if plan.is_none() {
            plan = bucket
                .get("planType")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        // A quota that does not say which model it is tied to is skipped, not
        // taken to be account-wide: that would present a reserve as the
        // allowance governing ordinary work.
        let (scope, model) = match bucket.get("normalModelSlug") {
            Some(Value::Null) => (Scope::Account, None),
            Some(Value::String(slug)) => (Scope::Model, Some(slug.clone())),
            _ => continue,
        };
        let credits = bucket.get("credits").filter(|c| !c.is_null()).cloned();
        for slot in ["primary", "secondary"] {
            let Some(window) = bucket.get(slot).and_then(Value::as_object) else {
                continue;
            };
            let Some(used_percent) = window.get("usedPercent").and_then(Value::as_f64) else {
                continue;
            };
            let resets_at = match window.get("resetsAt").and_then(instant_from_seconds) {
                Some(at) if at <= now => continue,
                other => other,
            };
            windows.push(UsageWindowReport {
                key: format!("{limit_id}.{slot}"),
                scope,
                model: model.clone(),
                used_fraction: used_percent / 100.0,
                resets_at,
                duration_minutes: window.get("windowDurationMins").and_then(Value::as_u64),
                observed_at,
                is_using_overage: None,
                credits: credits.clone(),
            });
        }
    }
    Some(HarnessUsageReport {
        harness: "codex".to_owned(),
        observed_at,
        ordinary_usage_allowed: payload.get("ordinaryUsageAllowed").and_then(Value::as_bool),
        plan,
        windows,
    })
}

fn antigravity_report(
    payload: &Value,
    observed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<HarnessUsageReport> {
    let groups = payload.get("groups")?.as_array()?;
    let mut windows = Vec::new();
    for group in groups {
        let model = group
            .get("description")
            .and_then(Value::as_str)
            .and_then(|description| description.strip_prefix("Models within this group: "))
            .filter(|list| !list.trim().is_empty())
            .map(pool_model_ids);
        if let Some(buckets) = group.get("buckets").and_then(Value::as_array) {
            windows.extend(buckets.iter().filter_map(|bucket| {
                antigravity_window(bucket, model.as_deref(), observed_at, now)
            }));
        }
    }
    Some(HarnessUsageReport {
        harness: "antigravity".to_owned(),
        observed_at,
        ordinary_usage_allowed: None,
        plan: None,
        windows,
    })
}

/// A pool's members as the ids `--model` takes, in `agy`'s order. `agy` lists
/// them by display name, separated by `, `; a name the model table does not
/// know is kept as written.
fn pool_model_ids(names: &str) -> String {
    names
        .split(", ")
        .map(|name| id_for_display_name(name.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn antigravity_window(
    bucket: &Value,
    model: Option<&str>,
    observed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<UsageWindowReport> {
    let id = bucket
        .get("id")?
        .as_str()
        .filter(|id| !id.trim().is_empty())?;
    let remaining = bucket.get("remaining_fraction")?.as_f64()?;
    if !(0.0..=1.0).contains(&remaining) {
        return None;
    }
    let resets_at = bucket
        .get("reset_time")
        .filter(|time| {
            time.as_str().is_some_and(|iso| {
                // Chrono also accepts a space separator, which the wire format does not.
                iso != "1970-01-01T00:00:00Z" && matches!(iso.as_bytes().get(10), Some(b'T' | b't'))
            })
        })
        .and_then(parse_instant);
    if resets_at.is_some_and(|at| at <= now) {
        return None;
    }
    let duration_minutes = match bucket.get("window").and_then(Value::as_str) {
        Some("5h") => Some(300),
        Some("weekly") => Some(10080),
        _ => None,
    };
    Some(UsageWindowReport {
        key: id.to_owned(),
        scope: Scope::ModelPool,
        model: model.map(str::to_owned),
        used_fraction: 1.0 - remaining,
        resets_at,
        duration_minutes,
        observed_at,
        is_using_overage: None,
        credits: None,
    })
}

fn parse_instant(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// A vendor reset time, epoch seconds as either harness stores it.
fn instant_from_seconds(value: &Value) -> Option<DateTime<Utc>> {
    let seconds = value.as_f64()?;
    #[allow(clippy::cast_possible_truncation)] // Epoch seconds, far below i64.
    let whole = seconds.floor() as i64;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let nanos = ((seconds - seconds.floor()) * 1e9) as u32;
    DateTime::from_timestamp(whole, nanos)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Value, json};
    use tokio::sync::Notify;

    use super::*;
    use crate::ops::test_support::TestEnv;

    const FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../tests/fixtures/usage-readings.json"
    ));

    /// The fixture's cases: name, the stored map, `now`, and the expected
    /// report keyed by harness.
    fn fixture_cases() -> Vec<(String, HarnessUsage, DateTime<Utc>, Value)> {
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        fixture["cases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| {
                let stored = HarnessUsage {
                    harnesses: serde_json::from_value(case["harnesses"].clone()).unwrap(),
                };
                let now = DateTime::parse_from_rfc3339(case["now"].as_str().unwrap())
                    .unwrap()
                    .with_timezone(&Utc);
                (
                    case["name"].as_str().unwrap().to_owned(),
                    stored,
                    now,
                    case["expected"].clone(),
                )
            })
            .collect()
    }

    /// The first case: the full store, for the tests that need one.
    fn fixture() -> (HarnessUsage, DateTime<Utc>, Value) {
        let (_, stored, now, expected) = fixture_cases().into_iter().next().unwrap();
        (stored, now, expected)
    }

    #[test]
    fn the_report_over_the_shared_fixture_is_what_both_readers_expect() {
        let cases = fixture_cases();
        assert!(cases.len() >= 2, "the fixture holds the cases");
        for (name, stored, now, expected) in cases {
            let report = report(&stored, None, None, now);
            assert_eq!(
                report.len(),
                expected.as_object().unwrap().len(),
                "{name}: one entry per expected harness"
            );
            for entry in &report {
                assert_eq!(
                    serde_json::to_value(entry).unwrap(),
                    expected[&entry.harness],
                    "{name}: {}",
                    entry.harness
                );
            }
        }
    }

    #[test]
    fn an_empty_store_is_an_empty_list_and_a_harness_without_windows_is_an_empty_entry() {
        assert!(report(&HarnessUsage::default(), None, None, Utc::now()).is_empty());
        let stored = HarnessUsage {
            harnesses: [(
                "claude_code".to_owned(),
                json!({ "observed_at": "2026-10-14T00:00:00Z", "payload": {}, "windows": {} }),
            )]
            .into_iter()
            .collect(),
        };
        let report = report(&stored, None, None, Utc::now());
        assert_eq!(report.len(), 1);
        assert!(report[0].windows.is_empty());
    }

    fn codex_usage(used_percent: u64) -> CodexAccountUsage {
        serde_json::from_value(json!({
            "ordinaryUsageAllowed": true,
            "rateLimitsByLimitId": {
                "codex": { "normalModelSlug": null, "planType": "pro",
                           "primary": { "usedPercent": used_percent, "windowDurationMins": 300 },
                           "secondary": null }
            }
        }))
        .unwrap()
    }

    fn antigravity_usage(remaining: f64) -> AntigravityAccountUsage {
        AntigravityAccountUsage {
            groups: vec![json!({
                "description": "Models within this group: Gemini",
                "buckets": [{"id": "gemini-5h", "window": "5h", "remaining_fraction": remaining}],
            })],
        }
    }

    fn park_reader<T: Clone + Send + Sync + 'static>(
        reader: &AccountUsageReader<T>,
        reading: T,
    ) -> (Arc<Notify>, Arc<Notify>, Arc<AtomicUsize>) {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let runs = Arc::new(AtomicUsize::new(0));
        reader.set_read(Arc::new({
            let (entered, release, runs) = (entered.clone(), release.clone(), runs.clone());
            move |_| {
                let (entered, release, reading) =
                    (entered.clone(), release.clone(), reading.clone());
                runs.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    Some(reading)
                })
            }
        }));
        (entered, release, runs)
    }

    #[tokio::test(start_paused = true)]
    async fn both_readers_start_together_and_share_one_caller_deadline() {
        for ready_harness in ["antigravity", "codex"] {
            let env = TestEnv::new();
            let (codex_started, codex_release, codex_runs) =
                park_reader(&env.state.codex_usage_reader, codex_usage(42));
            let (agy_started, agy_release, agy_runs) =
                park_reader(&env.state.antigravity_usage_reader, antigravity_usage(0.25));
            let cancel = CancellationToken::new();
            let budget = Duration::from_secs(45);
            let first = get_usage(env.handle(), budget, &cancel);
            let second = get_usage(env.handle(), budget, &cancel);
            tokio::pin!(first, second);
            assert!(futures::poll!(&mut first).is_pending());
            assert!(futures::poll!(&mut second).is_pending());
            let started = tokio::time::Instant::now();
            tokio::time::timeout(Duration::from_secs(1), async {
                tokio::join!(codex_started.notified(), agy_started.notified());
            })
            .await
            .expect("both reads must start before either is released");
            tokio::time::advance(Duration::from_secs(40)).await;
            let (ready, pending, scope) = if ready_harness == "antigravity" {
                (&agy_release, &codex_release, Scope::ModelPool)
            } else {
                (&codex_release, &agy_release, Scope::Account)
            };
            ready.notify_one();
            for report in [first.await.unwrap(), second.await.unwrap()] {
                assert_eq!(report.len(), 1);
                assert_eq!(report[0].harness, ready_harness);
                assert_eq!(report[0].windows[0].scope, scope);
            }
            assert_eq!(started.elapsed(), budget, "{ready_harness} finished first");
            assert_eq!(codex_runs.load(Ordering::SeqCst), 1);
            assert_eq!(agy_runs.load(Ordering::SeqCst), 1);

            pending.notify_one();
            let next = get_usage(env.handle(), budget, &cancel).await.unwrap();
            assert_eq!(
                next.len(),
                2,
                "the pending read survived both callers timing out"
            );
            assert_eq!(codex_runs.load(Ordering::SeqCst), 1);
            assert_eq!(agy_runs.load(Ordering::SeqCst), 1);
            assert!(lock(&env.state.harness_usage).harnesses.is_empty());
        }
    }

    #[tokio::test]
    async fn cancellation_reports_held_results_and_a_newer_window_reading() {
        let env = TestEnv::new();
        env.state.antigravity_usage_reader.set_read(Arc::new(|_| {
            Box::pin(async { Some(antigravity_usage(0.25)) })
        }));
        let cancel = CancellationToken::new();
        let budget = Duration::from_secs(45);
        get_usage(env.handle(), budget, &cancel).await.unwrap();
        let (started, release, _) = park_reader(&env.state.codex_usage_reader, codex_usage(14));
        // Age the Codex attempt made with an ineligible roster on the first call.
        env.state
            .codex_usage_reader
            .set_clock(Arc::new(|| Utc::now() + chrono::Duration::minutes(2)));
        let call = get_usage(env.handle(), budget, &cancel);
        tokio::pin!(call);
        assert!(futures::poll!(&mut call).is_pending());
        started.notified().await;
        let at =
            env.state.antigravity_usage_reader.latest().unwrap().1 + chrono::Duration::seconds(1);
        lock(&env.state.harness_usage).harnesses.insert(
            "antigravity".to_owned(),
            json!({ "observed_at": at, "payload": antigravity_usage(0.75) }),
        );
        cancel.cancel();
        let out = call.await.unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].observed_at, Some(at));
        assert!((out[0].windows[0].used_fraction - 0.25).abs() < f64::EPSILON);
        release.notify_one();
    }

    #[tokio::test]
    async fn a_no_agent_attempt_cools_down_both_readers() {
        let mut env = TestEnv::new();
        Arc::get_mut(&mut env.state).unwrap().spawns_real_harnesses = true;
        let clock = Arc::new(Mutex::new(at(0)));
        let read_now = Arc::new({
            let clock = clock.clone();
            move || *lock(&clock)
        });
        env.state.codex_usage_reader.set_clock(read_now.clone());
        env.state.antigravity_usage_reader.set_clock(read_now);
        let cancel = CancellationToken::new();
        let budget = Duration::from_secs(5);
        // The production readers return before resolving either CLI.
        assert!(
            get_usage(env.handle(), budget, &cancel)
                .await
                .unwrap()
                .is_empty()
        );
        env.state
            .codex_usage_reader
            .set_read(Arc::new(|_| Box::pin(async { Some(codex_usage(42)) })));
        env.state.antigravity_usage_reader.set_read(Arc::new(|_| {
            Box::pin(async { Some(antigravity_usage(0.25)) })
        }));
        *lock(&clock) = at(59);
        assert!(
            get_usage(env.handle(), budget, &cancel)
                .await
                .unwrap()
                .is_empty()
        );
        *lock(&clock) = at(60);
        assert_eq!(
            get_usage(env.handle(), budget, &cancel)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[cfg(unix)]
    mod fake_antigravity {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;
        use std::path::PathBuf;

        use switchboard_harness::antigravity::account_usage::{UsageResponse, read_usage_response};
        use tempfile::TempDir;

        use super::*;

        struct FakeCli {
            dir: TempDir,
            binary: PathBuf,
        }

        impl FakeCli {
            fn new() -> Self {
                let dir = TempDir::new().unwrap();
                let binary = dir.path().join("fake-agy");
                fs::write(
                    &binary,
                    r#"#!/bin/sh
root=$(/usr/bin/dirname "$0")
mode=$(/bin/cat "$root/mode")
printf '%s\n' "$*" >> "$root/args"
if [ "$*" = --version ]; then
    if [ "$mode" = stall-version ]; then exec /bin/sleep 30; fi
    echo 1.5.22
    exit 0
fi
if [ "$*" != 'usage --json' ]; then exit 3; fi
if [ "$mode" = stall-usage ]; then exec /bin/sleep 30; fi
if [ "$mode" = capped ]; then
    /bin/dd if=/dev/zero bs=1024 count=256 2>/dev/null | /usr/bin/tr '\000' ' '
fi
if [ "$mode" = incomplete ]; then printf '{'; exit 0; fi
echo '{"command":{"data":{"groups":[{"buckets":[{"id":"gemini-5h","remaining_fraction":0.25}]}]}}}'
if [ "$mode" = exit-two ]; then exit 2; fi
"#,
                )
                .unwrap();
                fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
                Self { dir, binary }
            }

            fn mode(&self, mode: &str) {
                fs::write(self.dir.path().join("mode"), mode).unwrap();
                fs::write(self.dir.path().join("args"), "").unwrap();
            }

            fn args(&self) -> String {
                fs::read_to_string(self.dir.path().join("args")).unwrap()
            }
        }

        #[tokio::test]
        async fn failed_processes_keep_the_last_reading_and_release_the_slot() {
            let env = TestEnv::new();
            let cli = FakeCli::new();
            let reader = &env.state.antigravity_usage_reader;
            let clock = Arc::new(Mutex::new(at(0)));
            reader.set_clock(Arc::new({
                let clock = clock.clone();
                move || *lock(&clock)
            }));
            reader.set_read(Arc::new({
                let binary = cli.binary.clone();
                move |_| {
                    let binary = binary.clone();
                    Box::pin(async move {
                        read_usage_response(&binary, Duration::from_secs(1))
                            .await
                            .and_then(UsageResponse::into_usage)
                            .ok()
                    })
                }
            }));
            let cancel = CancellationToken::new();
            let budget = Duration::from_secs(10);
            let args = "--version\nusage --json\n";
            cli.mode("success");
            let first = reader.reading(env.handle(), None, budget, &cancel).await;
            assert_eq!(first.as_ref().map(|(_, at)| *at), Some(at(0)));
            assert_eq!(cli.args(), args);

            for (i, mode) in [
                "exit-two",
                "capped",
                "incomplete",
                "stall-version",
                "stall-usage",
            ]
            .into_iter()
            .enumerate()
            {
                let now = i64::try_from(i + 1).unwrap() * 60;
                cli.mode(mode);
                *lock(&clock) = at(now);
                let out = reader.reading(env.handle(), None, budget, &cancel).await;
                assert_eq!(out, first, "{mode} must keep the old payload and timestamp");
                assert_eq!(
                    cli.args(),
                    if mode == "stall-version" {
                        "--version\n"
                    } else {
                        args
                    }
                );
                *lock(&clock) = at(now + 59);
                reader.reading(env.handle(), None, budget, &cancel).await;
                assert_eq!(
                    cli.args(),
                    if mode == "stall-version" {
                        "--version\n"
                    } else {
                        args
                    }
                );
            }

            *lock(&clock) = at(360);
            cli.mode("success");
            let out = reader.reading(env.handle(), None, budget, &cancel).await;
            assert_eq!(out.as_ref().map(|(_, at)| *at), Some(at(360)));
            assert_eq!(cli.args(), args);
        }
    }

    #[test]
    fn a_fresh_codex_reading_is_used_only_when_newer_than_the_stored_one() {
        let (stored, now, _) = fixture();
        let newer = now - chrono::Duration::seconds(30);
        let report_newer = report(&stored, Some(&(codex_usage(42), newer)), None, now);
        let codex = report_newer.iter().find(|r| r.harness == "codex").unwrap();
        assert_eq!(codex.observed_at, Some(newer));
        assert_eq!(codex.windows.len(), 1);
        assert!((codex.windows[0].used_fraction - 0.42).abs() < f64::EPSILON);
        assert_eq!(codex.plan.as_deref(), Some("pro"));

        let older = now - chrono::Duration::hours(1);
        let report_older = report(&stored, Some(&(codex_usage(42), older)), None, now);
        let codex = report_older.iter().find(|r| r.harness == "codex").unwrap();
        assert_eq!(codex.windows.len(), 4, "the stored reading stands");

        // With nothing stored for Codex, a fresh reading is still reported.
        let only_fresh = report(
            &HarnessUsage::default(),
            Some(&(codex_usage(7), now)),
            None,
            now,
        );
        assert_eq!(only_fresh.len(), 1);
        assert_eq!(only_fresh[0].harness, "codex");
    }

    /// A reader whose read counts its runs and waits at `gate` when given one.
    fn counting_reader(
        gate: Option<Arc<Notify>>,
        result: Option<CodexAccountUsage>,
    ) -> (Arc<AccountUsageReader<CodexAccountUsage>>, Arc<AtomicUsize>) {
        let runs = Arc::new(AtomicUsize::new(0));
        let reader = AccountUsageReader::new(Arc::new({
            let runs = Arc::clone(&runs);
            move |_handle| {
                runs.fetch_add(1, Ordering::SeqCst);
                let gate = gate.clone();
                let result = result.clone();
                Box::pin(async move {
                    if let Some(gate) = gate {
                        gate.notified().await;
                    }
                    result
                })
            }
        }));
        (Arc::new(reader), runs)
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-14T01:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
            + chrono::Duration::seconds(seconds)
    }

    #[tokio::test]
    async fn two_concurrent_calls_run_one_codex_process() {
        let env = TestEnv::new();
        let gate = Arc::new(Notify::new());
        let (reader, runs) = counting_reader(Some(Arc::clone(&gate)), Some(codex_usage(5)));
        let cancel = CancellationToken::new();
        let first = tokio::spawn({
            let (reader, handle, cancel) = (Arc::clone(&reader), env.handle(), cancel.clone());
            async move {
                reader
                    .reading(handle, None, Duration::from_secs(5), &cancel)
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let second = tokio::spawn({
            let (reader, handle, cancel) = (Arc::clone(&reader), env.handle(), cancel.clone());
            async move {
                reader
                    .reading(handle, None, Duration::from_secs(5), &cancel)
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        gate.notify_waiters();
        let (first, second) = (first.await.unwrap(), second.await.unwrap());
        assert_eq!(first.map(|(u, _)| u), Some(codex_usage(5)));
        assert_eq!(second.map(|(u, _)| u), Some(codex_usage(5)));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_reading_under_a_minute_old_is_returned_without_a_read() {
        let env = TestEnv::new();
        let (reader, runs) = counting_reader(None, Some(codex_usage(5)));
        let clock = Arc::new(Mutex::new(at(0)));
        reader.set_clock(Arc::new({
            let clock = Arc::clone(&clock);
            move || *lock(&clock)
        }));
        let cancel = CancellationToken::new();
        let first = reader
            .reading(env.handle(), None, Duration::from_secs(5), &cancel)
            .await;
        assert_eq!(first.as_ref().map(|(_, at)| *at), Some(at(0)));
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        *lock(&clock) = at(30);
        let again = reader
            .reading(env.handle(), None, Duration::from_secs(5), &cancel)
            .await;
        assert_eq!(again, first, "thirty seconds later, the same reading");
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        // The window's own reading counts too: a stored reading fresher than a
        // minute skips the read.
        *lock(&clock) = at(120);
        let stored_fresh = reader
            .reading(env.handle(), Some(at(100)), Duration::from_secs(5), &cancel)
            .await;
        assert_eq!(stored_fresh, first);
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        // Both a minute old: read again.
        *lock(&clock) = at(200);
        let fresh = reader
            .reading(env.handle(), Some(at(100)), Duration::from_secs(5), &cancel)
            .await;
        assert_eq!(fresh.map(|(_, at)| at), Some(at(200)));
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_failed_read_keeps_the_previous_reading_and_a_slow_one_finishes_later() {
        let env = TestEnv::new();
        let cancel = CancellationToken::new();
        let (reader, runs) = counting_reader(None, None);
        assert_eq!(
            reader
                .reading(env.handle(), None, Duration::from_secs(5), &cancel)
                .await,
            None
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        let gate = Arc::new(Notify::new());
        let (reader, runs) = counting_reader(Some(Arc::clone(&gate)), Some(codex_usage(9)));
        let slow = reader
            .reading(env.handle(), None, Duration::from_millis(50), &cancel)
            .await;
        assert_eq!(slow, None, "nothing held yet, so nothing to fall back to");
        gate.notify_waiters();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let landed = reader
            .reading(env.handle(), None, Duration::from_secs(5), &cancel)
            .await;
        assert_eq!(landed.map(|(u, _)| u), Some(codex_usage(9)));
        assert_eq!(
            runs.load(Ordering::SeqCst),
            1,
            "the slow read's result was kept"
        );
    }

    #[tokio::test]
    async fn get_usage_falls_back_to_the_stored_codex_reading_when_the_read_fails() {
        let env = TestEnv::new();
        let observed = Utc::now() - chrono::Duration::minutes(5);
        let resets = (Utc::now() + chrono::Duration::days(1)).timestamp();
        *lock(&env.state.harness_usage) = HarnessUsage {
            harnesses: [(
                "codex".to_owned(),
                json!({
                    "observed_at": observed.to_rfc3339(),
                    "payload": { "ordinaryUsageAllowed": true, "rateLimitsByLimitId": {
                        "codex": { "normalModelSlug": null, "planType": "plus",
                                   "primary": { "usedPercent": 12, "resetsAt": resets, "windowDurationMins": 300 },
                                   "secondary": null } } },
                }),
            )]
            .into_iter()
            .collect(),
        };
        env.state
            .codex_usage_reader
            .set_read(Arc::new(|_handle| Box::pin(async { None })));
        let report = get_usage(
            env.handle(),
            Duration::from_secs(5),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].harness, "codex");
        assert_eq!(report[0].observed_at, Some(observed));
        assert_eq!(report[0].windows[0].key, "codex.primary");
        assert!((report[0].windows[0].used_fraction - 0.12).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn a_failed_attempt_counts_toward_the_minute_so_a_hanging_codex_costs_one_read_per_minute()
     {
        let env = TestEnv::new();
        let (reader, runs) = counting_reader(None, None);
        let clock = Arc::new(Mutex::new(at(0)));
        reader.set_clock(Arc::new({
            let clock = Arc::clone(&clock);
            move || *lock(&clock)
        }));
        let cancel = CancellationToken::new();
        let budget = Duration::from_secs(5);
        assert_eq!(
            reader.reading(env.handle(), None, budget, &cancel).await,
            None
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        *lock(&clock) = at(30);
        assert_eq!(
            reader.reading(env.handle(), None, budget, &cancel).await,
            None
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1, "no retry within the minute");

        *lock(&clock) = at(60);
        assert_eq!(
            reader.reading(env.handle(), None, budget, &cancel).await,
            None
        );
        assert_eq!(runs.load(Ordering::SeqCst), 2, "retried after the minute");
    }

    #[tokio::test]
    async fn the_report_takes_readings_the_window_saved_during_the_codex_wait() {
        let env = TestEnv::new();
        let gate = Arc::new(Notify::new());
        // The read says when it has entered, so the test can be sure the
        // call's first look at the store came before the swap below.
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        // The reader under test is the state's own, so `get_usage` uses it.
        env.state.codex_usage_reader.set_read(Arc::new({
            let gate = Arc::clone(&gate);
            move |_handle| {
                let gate = Arc::clone(&gate);
                let entered_tx = Arc::clone(&entered_tx);
                Box::pin(async move {
                    if let Some(entered) = lock(&entered_tx).take() {
                        let _ = entered.send(());
                    }
                    gate.notified().await;
                    None
                })
            }
        }));
        let resets = (Utc::now() + chrono::Duration::days(1)).timestamp();
        let claude = |utilization: f64, observed: DateTime<Utc>| {
            json!({
                "observed_at": observed.to_rfc3339(),
                "payload": {},
                "windows": { "five_hour": {
                    "window": { "utilization": utilization, "resetsAt": resets },
                    "observed_at": observed.to_rfc3339(), "model": "claude-fable-5-1",
                } },
            })
        };
        let codex = |used: u64, observed: DateTime<Utc>| {
            json!({
                "observed_at": observed.to_rfc3339(),
                "payload": { "ordinaryUsageAllowed": true, "rateLimitsByLimitId": {
                    "codex": { "normalModelSlug": null, "planType": "plus",
                               "primary": { "usedPercent": used, "resetsAt": resets, "windowDurationMins": 300 },
                               "secondary": null } } },
            })
        };
        let earlier = Utc::now() - chrono::Duration::minutes(10);
        let later = Utc::now() - chrono::Duration::minutes(2);
        *lock(&env.state.harness_usage) = HarnessUsage {
            harnesses: [
                ("claude_code".to_owned(), claude(0.2, earlier)),
                ("codex".to_owned(), codex(10, earlier)),
            ]
            .into_iter()
            .collect(),
        };
        let call = tokio::spawn({
            let handle = env.handle();
            async move { get_usage(handle, Duration::from_secs(5), &CancellationToken::new()).await }
        });
        entered_rx.await.unwrap();
        // The window saves newer readings for both harnesses while the read
        // is held open.
        *lock(&env.state.harness_usage) = HarnessUsage {
            harnesses: [
                ("claude_code".to_owned(), claude(0.9, later)),
                ("codex".to_owned(), codex(95, later)),
            ]
            .into_iter()
            .collect(),
        };
        gate.notify_one();
        let report = call.await.unwrap().unwrap();
        let claude = report.iter().find(|r| r.harness == "claude_code").unwrap();
        assert!((claude.windows[0].used_fraction - 0.9).abs() < f64::EPSILON);
        let codex = report.iter().find(|r| r.harness == "codex").unwrap();
        assert!((codex.windows[0].used_fraction - 0.95).abs() < f64::EPSILON);
        assert_eq!(codex.observed_at, Some(later));
    }
}
