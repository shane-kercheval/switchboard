//! The Claude Code and Codex model catalogs shared with the window.
//! Antigravity's catalog is in [`crate::antigravity::model_catalog`].

use std::sync::LazyLock;

use serde::Deserialize;
use switchboard_core::{AUTO_COMPACTION_LIMIT, AgentRecord, HarnessKind};

const CLAUDE_CODE: &str = include_str!("../../../desktop/src/lib/claudeCodeModels.json");
const CODEX: &str = include_str!("../../../desktop/src/lib/codexModels.json");

/// The picker choices and additional model IDs Switchboard knows.
#[derive(Debug, Deserialize)]
pub struct ModelList {
    pub models: Vec<ModelOption>,
    pub efforts: Vec<String>,
    /// The sizes an agent's compaction limit can take, smallest first.
    /// [`AUTO_COMPACTION_LIMIT`] is always an option and is not a row.
    pub compaction_limits: Vec<CompactionLimit>,
    pub left_out: Vec<ModelOption>,
}

#[derive(Debug, Deserialize)]
pub struct CompactionLimit {
    /// The name an agent's record and the MCP tools use.
    pub value: String,
    /// The window's display name.
    pub label: String,
    /// The limit in tokens, which a gauge divides by.
    pub tokens: u32,
    /// Codex only: the raw window to pass, of which Codex uses `tokens`.
    pub model_context_window: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct ModelOption {
    /// What `--model` takes.
    pub value: String,
    /// The window's display name.
    pub label: String,
    pub efforts: Option<Vec<String>>,
    pub target: Option<String>,
    /// The most tokens a conversation on the model can hold. An alias row
    /// leaves this and the next to its target.
    pub context_window: Option<u32>,
    /// The harness's own compaction limit for the model, in tokens.
    pub auto_compaction_limit: Option<u32>,
}

impl ModelList {
    pub fn callable_models(&self) -> impl Iterator<Item = &ModelOption> {
        self.models.iter().chain(&self.left_out)
    }

    /// A known model without effort returns an empty slice. An unknown ID returns `None`.
    #[must_use]
    pub fn efforts_for(&self, id: &str) -> Option<&[String]> {
        Some(
            self.provider_model(id)?
                .efforts
                .as_deref()
                .unwrap_or_default(),
        )
    }

    /// The row holding `id`'s facts: its target's for an alias, else its own.
    fn provider_model(&self, id: &str) -> Option<&ModelOption> {
        let model = self.callable_models().find(|model| model.value == id)?;
        match &model.target {
            Some(target) => self.left_out.iter().find(|model| model.value == *target),
            None => Some(model),
        }
    }

    /// The context window of a listed model. `id` is compared as written, so an
    /// id ending in `[1m]` is not listed: it can have a larger window than the
    /// same id without the suffix.
    #[must_use]
    pub fn context_window(&self, id: &str) -> Option<u32> {
        self.provider_model(id)?.context_window
    }

    /// The tokens `auto` stands for on `model`, or `None` when no model is set
    /// or the model is not listed.
    #[must_use]
    pub fn auto_compaction_limit(&self, model: Option<&str>) -> Option<u32> {
        self.provider_model(model?)?.auto_compaction_limit
    }

    /// The sizes that fit `model`, smallest first. Every size fits when no
    /// model is set or the model is not listed.
    pub fn fitting_compaction_limits(
        &self,
        model: Option<&str>,
    ) -> impl Iterator<Item = &CompactionLimit> {
        let window = model.and_then(|id| self.context_window(id));
        self.compaction_limits
            .iter()
            .filter(move |limit| window.is_none_or(|window| limit.tokens <= window))
    }

    /// Whether `name` is `auto` or one of the sizes, whatever the model.
    #[must_use]
    pub fn has_compaction_limit(&self, name: &str) -> bool {
        name == AUTO_COMPACTION_LIMIT
            || self
                .compaction_limits
                .iter()
                .any(|limit| limit.value == name)
    }

    /// The tokens `effective` stands for on `model`, where `effective` is a
    /// setting in effect ([`effective_compaction_limit`]), not a saved one: a
    /// size is not checked against the model here. `None` for `auto` on a model
    /// that is not listed.
    #[must_use]
    pub fn compaction_limit_tokens(&self, effective: &str, model: Option<&str>) -> Option<u32> {
        if effective == AUTO_COMPACTION_LIMIT {
            return self.auto_compaction_limit(model);
        }
        self.compaction_limits
            .iter()
            .find(|limit| limit.value == effective)
            .map(|limit| limit.tokens)
    }
}

/// The list of a harness with a compaction limit. `None` for Antigravity, and
/// for a list that does not parse, which the tests rule out.
#[must_use]
pub fn for_harness(harness: HarnessKind) -> Option<&'static ModelList> {
    match harness {
        HarnessKind::ClaudeCode => claude_code().ok(),
        HarnessKind::Codex => codex().ok(),
        _ => None,
    }
}

/// The compaction limit in effect for an agent: its saved setting, or `auto`
/// while its model is too small for that size or the table holds no such name.
/// With no saved value it starts from the harness's default. `None` only for a
/// harness without a limit. Everything that reads an agent's limit
/// goes through this, so the saved setting is never rewritten to fit a model.
#[must_use]
pub fn effective_compaction_limit(
    harness: HarnessKind,
    model: Option<&str>,
    saved: Option<&str>,
) -> Option<&'static str> {
    let list = for_harness(harness)?;
    let saved = saved.or_else(|| harness.default_compaction_limit())?;
    Some(
        list.fitting_compaction_limits(model)
            .find(|limit| limit.value == saved)
            .map_or(AUTO_COMPACTION_LIMIT, |limit| limit.value.as_str()),
    )
}

pub fn claude_code() -> Result<&'static ModelList, &'static serde_json::Error> {
    static LIST: LazyLock<Result<ModelList, serde_json::Error>> =
        LazyLock::new(|| serde_json::from_str(CLAUDE_CODE));
    LIST.as_ref()
}

/// Claude Code uses `[1m]` to select the context window of the same model.
#[must_use]
pub fn claude_base_model_id(id: &str) -> &str {
    id.strip_suffix("[1m]").unwrap_or(id)
}

pub fn codex() -> Result<&'static ModelList, &'static serde_json::Error> {
    static LIST: LazyLock<Result<ModelList, serde_json::Error>> =
        LazyLock::new(|| serde_json::from_str(CODEX));
    LIST.as_ref()
}

/// The size in effect for `agent`, or `None` on `auto` and on a harness without
/// a limit. What a process started for the agent has to be told.
#[must_use]
pub fn compaction_size_in_effect(agent: &AgentRecord) -> Option<&'static CompactionLimit> {
    let effective = effective_compaction_limit(
        agent.harness,
        agent.model.as_deref(),
        agent.compaction_limit.as_deref(),
    )?;
    for_harness(agent.harness)?
        .compaction_limits
        .iter()
        .find(|limit| limit.value == effective)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn both_lists_parse_with_models_and_efforts() {
        for (name, list) in [("claude_code", claude_code()), ("codex", codex())] {
            let list = list.unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(!list.models.is_empty(), "{name} lists no model");
            assert!(!list.efforts.is_empty(), "{name} lists no effort");
            let mut ids = BTreeSet::new();
            for model in list.callable_models() {
                assert!(
                    ids.insert(model.value.as_str()),
                    "{name} lists {} more than once",
                    model.value
                );
                assert!(
                    !model.value.trim().is_empty() && !model.label.trim().is_empty(),
                    "{name} has a blank model value or label"
                );
                assert!(
                    list.efforts_for(&model.value).is_some(),
                    "{name} alias {} has no target in the catalog",
                    model.value
                );
            }
        }
    }

    #[test]
    fn every_listed_model_has_a_window_and_an_auto_limit_within_it() {
        for harness in [HarnessKind::ClaudeCode, HarnessKind::Codex] {
            let list = for_harness(harness).unwrap();
            for model in list.callable_models() {
                let id = model.value.as_str();
                let window = list.context_window(id).expect(id);
                let auto = list.auto_compaction_limit(Some(id)).expect(id);
                assert!(0 < auto && auto <= window, "{id}: {auto} of {window}");
            }
            assert!(
                list.compaction_limits
                    .is_sorted_by_key(|limit| limit.tokens),
                "{harness:?} lists its sizes out of order"
            );
            assert!(
                list.compaction_limits
                    .iter()
                    .all(|limit| limit.model_context_window.is_some()
                        == (harness == HarnessKind::Codex)),
                "{harness:?}: a raw window belongs to every Codex size and no other"
            );
            let built_in = harness.default_compaction_limit().unwrap();
            assert!(
                list.has_compaction_limit(built_in),
                "{harness:?}: {built_in}"
            );
        }
    }

    #[derive(Deserialize)]
    struct LimitCases {
        cases: Vec<LimitCase>,
    }

    #[derive(Deserialize)]
    struct LimitCase {
        name: String,
        harness: HarnessKind,
        model: Option<String>,
        saved: Option<String>,
        sizes: Vec<String>,
        effective: Option<String>,
        tokens: Option<u32>,
        auto_tokens: Option<u32>,
    }

    #[test]
    fn compaction_limits_follow_the_shared_cases() {
        let fixture: LimitCases = serde_json::from_str(include_str!(
            "../../../desktop/tests/fixtures/compaction-limit.json"
        ))
        .unwrap();
        assert!(!fixture.cases.is_empty());
        for case in fixture.cases {
            let model = case.model.as_deref();
            let list = for_harness(case.harness);
            let sizes: Vec<&str> = list
                .iter()
                .flat_map(|list| list.fitting_compaction_limits(model))
                .map(|limit| limit.value.as_str())
                .collect();
            let effective = effective_compaction_limit(case.harness, model, case.saved.as_deref());
            let tokens = list
                .zip(effective)
                .and_then(|(list, effective)| list.compaction_limit_tokens(effective, model));
            let auto_tokens = list.and_then(|list| list.auto_compaction_limit(model));

            assert_eq!(sizes, case.sizes, "{}: sizes", case.name);
            assert_eq!(
                effective,
                case.effective.as_deref(),
                "{}: effective",
                case.name
            );
            assert_eq!(tokens, case.tokens, "{}: tokens", case.name);
            assert_eq!(auto_tokens, case.auto_tokens, "{}: auto", case.name);
            assert_eq!(
                list.and_then(|list| list.compaction_limit_tokens("700k", model)),
                None,
                "{}: a name that is no option has no tokens",
                case.name
            );
        }
    }
}
