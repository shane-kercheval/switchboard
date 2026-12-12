//! The Claude Code and Codex model catalogs shared with the window.
//! Antigravity's catalog is in [`crate::antigravity::model_catalog`].

use std::sync::LazyLock;

use serde::Deserialize;

const CLAUDE_CODE: &str = include_str!("../../../desktop/src/lib/claudeCodeModels.json");
const CODEX: &str = include_str!("../../../desktop/src/lib/codexModels.json");

/// The picker choices and additional model IDs Switchboard knows.
#[derive(Debug, Deserialize)]
pub struct ModelList {
    pub models: Vec<ModelOption>,
    pub efforts: Vec<String>,
    pub left_out: Vec<ModelOption>,
}

#[derive(Debug, Deserialize)]
pub struct ModelOption {
    /// What `--model` takes.
    pub value: String,
    /// The window's display name.
    pub label: String,
    pub efforts: Option<Vec<String>>,
    pub target: Option<String>,
}

impl ModelList {
    pub fn callable_models(&self) -> impl Iterator<Item = &ModelOption> {
        self.models.iter().chain(&self.left_out)
    }

    /// A known model without effort returns an empty slice. An unknown ID returns `None`.
    #[must_use]
    pub fn efforts_for(&self, id: &str) -> Option<&[String]> {
        let model = self.callable_models().find(|model| model.value == id)?;
        let provider_model = match &model.target {
            Some(target) => self.left_out.iter().find(|model| model.value == *target)?,
            None => model,
        };
        Some(provider_model.efforts.as_deref().unwrap_or_default())
    }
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
}
