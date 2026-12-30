//! The shared Antigravity model catalog, checked against agy.
//!
//! The table is `desktop/src/lib/antigravityModels.json`. The frontend reads it
//! for its pickers, and the harness crate embeds it for Rust clients.
//! The file holds the models the pickers offer, the models left out on
//! purpose, and the retired models `agy` no longer accepts, which the window
//! still names for agents saved on them. Google adds and retires Antigravity
//! models without a CLI release, so the live test compares the offered and
//! left-out lists together with `agy`'s own list and checks that `agy` lists no
//! retired model: a model Google adds, retires or restores fails
//! `make test-live-antigravity` instead of a user's new agent.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use futures::StreamExt;
use serde::Deserialize;
use switchboard_core::{AgentRecord, HarnessKind, SessionLocator};
use switchboard_harness::antigravity::EFFORT_LEVELS;
use switchboard_harness::antigravity::model_catalog::{
    Model, ModelCatalog, UnlistedModel, catalog as model_catalog,
};
use switchboard_harness::{
    AdapterEvent, AntigravityAdapter, DispatchOptions, HarnessAdapter, Turn, TurnOutcome,
    load_antigravity_transcript,
};
use uuid::Uuid;

use crate::preferences::Preferences;

/// Each model's effort levels, `None` for a model that takes no `--effort`.
type Catalog = BTreeMap<String, Option<BTreeSet<String>>>;

fn parsed_table() -> &'static ModelCatalog {
    model_catalog().expect("antigravityModels.json parses")
}

fn as_catalog<'a>(models: impl IntoIterator<Item = &'a Model>) -> Catalog {
    models
        .into_iter()
        .map(|model| {
            let efforts = model.efforts.as_ref().map(|e| e.iter().cloned().collect());
            (model.value.clone(), efforts)
        })
        .collect()
}

/// The offered and the left-out models together: every model `agy` should
/// list, which is what must equal `agy`'s list.
fn table() -> Catalog {
    as_catalog(parsed_table().callable_models())
}

#[derive(Deserialize)]
struct CliOutput {
    command: CliCommand,
}

#[derive(Deserialize)]
struct CliCommand {
    data: CliData,
}

#[derive(Deserialize)]
struct CliData {
    models: Vec<CliModel>,
}

#[derive(Deserialize)]
struct CliModel {
    id: String,
    label: String,
}

/// The models in `agy --output-format json models` output, by base model.
/// `agy` lists a model with effort levels once per level, the level folded
/// into both the id and the label (`gemini-3.8-flash-high`,
/// `Gemini 3.8 Flash (High)`), and a model without levels once, bare.
fn cli_catalog(rows: &[CliModel]) -> Catalog {
    let mut catalog = Catalog::new();
    for CliModel { id, label } in rows {
        if let Some((base, _, level)) = folded_level(id, label) {
            catalog
                .entry(base.to_owned())
                .or_insert(None)
                .get_or_insert_with(BTreeSet::new)
                .insert(level);
        } else {
            catalog.entry(id.clone()).or_insert(None);
        }
    }
    catalog
}

/// The base ID, base label and level of a folded entry, or `None` for a bare one. A
/// trailing parenthetical is a folded level only when it names one of
/// [`EFFORT_LEVELS`]; anything else, like `(Thinking)`, is part of the name.
fn folded_level<'a, 'b>(id: &'a str, label: &'b str) -> Option<(&'a str, &'b str, String)> {
    let (base_label, suffix) = label.strip_suffix(')')?.rsplit_once(" (")?;
    let level = suffix.to_lowercase();
    if !EFFORT_LEVELS.contains(&level.as_str()) {
        return None;
    }
    let base = id.strip_suffix(level.as_str())?.strip_suffix('-')?;
    Some((base, base_label, level))
}

/// Each row whose label differs from the table's label for an offered or
/// left-out model. Switchboard turns `agy`'s display names into ids by these
/// labels, so a renamed model would otherwise reach callers by its display name.
fn label_differences(table: &ModelCatalog, rows: &[CliModel]) -> Vec<String> {
    rows.iter()
        .filter_map(|CliModel { id, label }| {
            let (base, label) = folded_level(id, label)
                .map_or((id.as_str(), label.as_str()), |(base, label, _)| {
                    (base, label)
                });
            let model = table.callable_model(base)?;
            (label != model.label).then(|| {
                format!(
                    "{id}: the table's base label is {:?}, agy lists {label:?}",
                    model.label
                )
            })
        })
        .collect()
}

/// Every way `cli` differs from `table`, one line each, so a failure says what
/// to change.
fn differences(table: &Catalog, cli: &Catalog) -> Vec<String> {
    let mut lines = Vec::new();
    for (model, efforts) in table {
        match cli.get(model) {
            None => lines.push(format!("{model}: in the table, but agy does not list it")),
            Some(listed) if listed != efforts => lines.push(format!(
                "{model}: the table has efforts {efforts:?}, agy lists {listed:?}"
            )),
            Some(_) => {}
        }
    }
    for (model, efforts) in cli {
        if !table.contains_key(model) {
            lines.push(format!(
                "{model}: agy lists it with efforts {efforts:?}, the table lacks it"
            ));
        }
    }
    lines
}

/// The retired models `cli` lists again, one line each.
fn restored(retired: &[UnlistedModel], cli: &Catalog) -> Vec<String> {
    retired
        .iter()
        .filter(|retired| cli.contains_key(&retired.model.value))
        .map(|retired| {
            format!(
                "{}: retired in the table, but agy lists it again",
                retired.model.value
            )
        })
        .collect()
}

fn catalog(entries: &[(&str, Option<&[&str]>)]) -> Catalog {
    entries
        .iter()
        .map(|(model, efforts)| {
            let efforts = efforts.map(|levels| levels.iter().map(|&l| l.to_owned()).collect());
            ((*model).to_owned(), efforts)
        })
        .collect()
}

#[test]
fn the_cli_model_list_groups_folded_levels_by_base_model() {
    // Shaped like agy 1.4.2's output. The two Claude 4.6 entries are as
    // `agy models` listed them at 1.1.19: bare, with `(Thinking)` in the label,
    // and for Opus in the id too.
    let stdout = r#"{"status":"SUCCESS","command":{"name":"models","data":{"models":[
        {"id":"gemini-3.8-flash-high","label":"Gemini 3.8 Flash (High)"},
        {"id":"gemini-3.8-flash-low","label":"Gemini 3.8 Flash (Low)"},
        {"id":"gpt-oss-120b-medium","label":"GPT-OSS 120B (Medium)"},
        {"id":"claude-sonnet-4-6","label":"Claude Sonnet 4.6 (Thinking)"},
        {"id":"claude-opus-4-6-thinking","label":"Claude Opus 4.6 (Thinking)"}
    ]}}}"#;

    let output: CliOutput = serde_json::from_str(stdout).unwrap();
    assert_eq!(
        cli_catalog(&output.command.data.models),
        catalog(&[
            ("gemini-3.8-flash", Some(&["high", "low"])),
            ("gpt-oss-120b", Some(&["medium"])),
            ("claude-sonnet-4-6", None),
            ("claude-opus-4-6-thinking", None),
        ])
    );
}

#[test]
fn offered_and_left_out_labels_must_match_at_each_level() {
    let rows = [
        CliModel {
            id: "gemini-4-carbon-low".to_owned(),
            label: "Gemini 4 Carbon (Low)".to_owned(),
        },
        CliModel {
            id: "gemini-4-carbon-high".to_owned(),
            label: "Gemini Carbon (High)".to_owned(),
        },
        CliModel {
            id: "claude-opus-5-5-high".to_owned(),
            label: "Claude Opus 5.5 (High)".to_owned(),
        },
        CliModel {
            id: "gemini-pro-orchestrator-neon".to_owned(),
            label: "Orchestrator Neon".to_owned(),
        },
    ];
    assert_eq!(
        label_differences(parsed_table(), &rows),
        [
            r#"gemini-4-carbon-high: the table's base label is "Gemini 4 Carbon", agy lists "Gemini Carbon""#,
            r#"gemini-pro-orchestrator-neon: the table's base label is "Orchestrator (Neon)", agy lists "Orchestrator Neon""#,
        ]
    );
}

#[test]
fn id_lookup_includes_left_out_and_retired_models() {
    let catalog = parsed_table();
    assert_eq!(
        catalog.id_for_label("Gemini 4 Carbon"),
        Some("gemini-4-carbon")
    );
    assert_eq!(
        catalog.id_for_label("Orchestrator (Carbon)"),
        Some("gemini-pro-orchestrator")
    );
    assert_eq!(
        catalog.id_for_label("Orchestrator (Argon, old id)"),
        Some("gemini-pro-orchestrator-g1-pro")
    );
    assert!(catalog.id_for_label("gemini-4-carbon").is_none());
    assert!(catalog.id_for_label("Custom Model").is_none());
}

#[test]
fn every_difference_names_the_model_and_what_changed() {
    let table = catalog(&[
        ("kept", Some(&["low"])),
        ("retired", Some(&["low"])),
        ("relevelled", Some(&["low", "high"])),
    ]);
    let cli = catalog(&[
        ("kept", Some(&["low"])),
        ("relevelled", Some(&["medium"])),
        ("launched", None),
    ]);

    assert_eq!(
        differences(&table, &cli),
        [
            r#"relevelled: the table has efforts Some({"high", "low"}), agy lists Some({"medium"})"#,
            "retired: in the table, but agy does not list it",
            "launched: agy lists it with efforts None, the table lacks it",
        ]
    );
    assert!(differences(&table, &table).is_empty());
}

#[test]
fn a_retired_model_agy_lists_again_is_reported() {
    let retired = |value: &str| UnlistedModel {
        model: Model {
            value: value.to_owned(),
            label: value.to_owned(),
            efforts: None,
        },
        reason: "gone".to_owned(),
    };
    let cli = catalog(&[("restored", Some(&["low"])), ("listed", None)]);

    assert_eq!(
        restored(&[retired("restored"), retired("still-gone")], &cli),
        ["restored: retired in the table, but agy lists it again"]
    );
}

/// The pickers key their buttons by model id, and [`table`] folds the file into
/// a map, so a repeated id, including one in two lists, would pass the live
/// comparison while breaking the window.
#[test]
fn each_model_id_appears_once_in_the_table() {
    let table = parsed_table();
    let mut seen = BTreeSet::new();
    let left_out = table.left_out.iter().map(|left_out| &left_out.model);
    let retired = table.retired.iter().map(|retired| &retired.model);
    for model in table.models.iter().chain(left_out).chain(retired) {
        assert!(
            seen.insert(model.value.as_str()),
            "{} appears more than once in antigravityModels.json",
            model.value
        );
    }
}

/// Switchboard turns the display names `agy` writes back into ids through this
/// table, so two models sharing a label would make that lookup pick one of them.
#[test]
fn each_model_label_appears_once_in_the_table() {
    let table = parsed_table();
    let mut seen = BTreeSet::new();
    let left_out = table.left_out.iter().map(|left_out| &left_out.model);
    let retired = table.retired.iter().map(|retired| &retired.model);
    for model in table.models.iter().chain(left_out).chain(retired) {
        assert!(
            seen.insert(model.label.as_str()),
            "the label {} appears more than once in antigravityModels.json",
            model.label
        );
    }
}

/// Leaving a model out is a product decision, and the file is where a reader
/// of the table finds out why and when a retired model went.
#[test]
fn every_left_out_or_retired_model_says_why() {
    let table = parsed_table();
    for entry in table.left_out.iter().chain(&table.retired) {
        assert!(
            !entry.reason.trim().is_empty(),
            "{} is left out of or retired in antigravityModels.json with no reason",
            entry.model.value
        );
    }
}

#[test]
fn the_built_in_antigravity_defaults_name_only_offered_models() {
    let offered = as_catalog(&parsed_table().models);
    let preferences = Preferences::default();
    let defaults = &preferences.agent_defaults[&HarnessKind::Antigravity];

    for model in &defaults.model_choices {
        assert!(
            offered.contains_key(model),
            "built-in quick choice {model} is not offered in antigravityModels.json"
        );
    }
    let default_model = defaults.default_model.as_deref().unwrap();
    let default_effort = defaults.default_effort.as_deref().unwrap();
    assert!(
        offered[default_model]
            .as_ref()
            .is_some_and(|levels| levels.contains(default_effort)),
        "the built-in default {default_model} does not take {default_effort}"
    );
}

/// `agy models` sends no prompt: it fetches the account's model list, so this
/// costs no quota. The global `--output-format` goes before the subcommand;
/// `agy models --output-format json` is a usage error.
#[test]
#[ignore = "requires antigravity installed — run with: make test-live"]
#[serial_test::serial(antigravity)]
fn live_antigravity_model_table_matches_the_cli_model_list() {
    let output = Command::new("agy")
        .args(["--output-format", "json", "models"])
        .stdin(Stdio::null())
        .output()
        .expect("agy must be on PATH");
    assert!(
        output.status.success(),
        "agy models failed ({}). Confirm agy is signed in.",
        output.status
    );

    let output: CliOutput = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "agy's model list is not the expected JSON ({:?}, line {}, column {}). \
             Confirm agy is signed in.",
            e.classify(),
            e.line(),
            e.column()
        )
    });
    let rows = &output.command.data.models;
    let cli = cli_catalog(rows);
    let mut differences = differences(&table(), &cli);
    differences.extend(restored(&parsed_table().retired, &cli));
    differences.extend(label_differences(parsed_table(), rows));
    assert!(
        differences.is_empty(),
        "desktop/src/lib/antigravityModels.json no longer matches agy's model list for the \
         signed-in account. Business and Google Cloud sign-ins can hide models, so before \
         moving a model reported missing into `retired`, confirm it is gone: dispatch it bare \
         with `agy -p ack --model <id>` and no `--effort` (it then reports `not recognized as \
         a known model`; with `--effort` agy misreports an unknown model as `--effort is not \
         supported`), or check from a second account. Keep a retired model's label and \
         levels, so agents saved on it still show them. A model agy newly lists, or lists \
         again, goes in `models` (offered) or `left_out` (with a reason); which is a product \
         decision. Then update the file, and any default that names a model agy dropped \
         (DEFAULT_AGENT_SELECTIONS in agentSelection.ts, default_agent_defaults in \
         preferences.rs), and record the change in harness-behavior.md §3.3/§3.4:\n{}",
        differences.join("\n")
    );
}

/// What one dispatch of an offered model reported, live and on reopen.
struct DispatchReport {
    outcome: Option<TurnOutcome>,
    live: Option<(Option<String>, Option<String>)>,
    reopened: Option<(Option<String>, Option<String>)>,
}

async fn dispatch_ack(
    adapter: &AntigravityAdapter,
    model: &str,
    effort: Option<&str>,
) -> DispatchReport {
    let cwd = tempfile::TempDir::new().expect("tempdir");
    let agent = AgentRecord {
        model: Some(model.to_owned()),
        effort: effort.map(str::to_owned),
        model_choices: Vec::new(),
        effort_choices: Vec::new(),
        compaction_limit: None,
        forked_from_session: None,
        id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        name: "model-table-agy".to_owned(),
        harness: HarnessKind::Antigravity,
        session_locator: None,
        created_at: chrono::Utc::now(),
    };
    let stream = adapter
        .dispatch(
            &agent,
            cwd.path(),
            "Reply with only the word ack.",
            Uuid::now_v7(),
            DispatchOptions::default(),
        )
        .await
        .expect("agy must be on PATH");
    let events: Vec<AdapterEvent> = stream.collect().await;

    let mut report = DispatchReport {
        outcome: None,
        live: None,
        reopened: None,
    };
    let mut conversation = None;
    for event in events {
        match event {
            AdapterEvent::TurnEnd {
                outcome,
                model,
                effort,
                ..
            } => {
                report.outcome = Some(outcome);
                report.live = Some((model, effort));
            }
            AdapterEvent::SessionLocatorCaptured {
                locator: SessionLocator::Uuid(uuid),
            } => conversation = Some(uuid),
            _ => {}
        }
    }
    if let Some(conversation) = conversation {
        let home = PathBuf::from(std::env::var("HOME").expect("HOME set"));
        let transcript =
            load_antigravity_transcript(&home, cwd.path(), Some(conversation), agent.id)
                .expect("the conversation reopens");
        report.reopened = transcript
            .turns
            .into_iter()
            .rev()
            .find_map(|turn| match turn {
                Turn::Agent { model, effort, .. } => Some((model, effort)),
                _ => None,
            });
    }
    report
}

/// Dispatches every offered model at every level the table lists for it, and
/// checks that the live turn and the reopened history name the model by its id
/// and level, whichever of `agy`'s two model reports supplied them.
#[tokio::test]
#[ignore = "requires antigravity installed — run with: make test-live"]
#[serial_test::serial(antigravity)]
async fn live_antigravity_offered_models_dispatch_at_every_level() {
    let adapter = AntigravityAdapter::new();
    let mut failures = Vec::new();
    for model in &parsed_table().models {
        let levels: Vec<Option<String>> = match &model.efforts {
            Some(levels) => levels.iter().cloned().map(Some).collect(),
            None => vec![None],
        };
        for level in levels {
            let pair = format!(
                "{} {}",
                model.value,
                level.as_deref().unwrap_or("(no effort)")
            );
            let report = dispatch_ack(&adapter, &model.value, level.as_deref()).await;
            let expected = Some((Some(model.value.clone()), level.clone()));
            if !matches!(report.outcome, Some(TurnOutcome::Completed)) {
                failures.push(format!("{pair}: the turn ended {:?}", report.outcome));
            }
            if report.live != expected {
                failures.push(format!(
                    "{pair}: live (model, effort) was {:?}, expected {expected:?}",
                    report.live
                ));
            }
            if report.reopened != expected {
                failures.push(format!(
                    "{pair}: reopened (model, effort) was {:?}, expected {expected:?}",
                    report.reopened
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
