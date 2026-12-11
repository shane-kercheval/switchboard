//! The Claude Code and Codex models and efforts shared with Switchboard's
//! pickers. Antigravity's, whose efforts differ per model, are in
//! [`crate::antigravity::model_catalog`].

use std::sync::LazyLock;

use serde::Deserialize;

const CLAUDE_CODE: &str = include_str!("../../../desktop/src/lib/claudeCodeModels.json");
const CODEX: &str = include_str!("../../../desktop/src/lib/codexModels.json");

/// One harness's offered models, and the efforts offered for every one of them.
#[derive(Debug, Deserialize)]
pub struct ModelList {
    pub models: Vec<ModelOption>,
    pub efforts: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct ModelOption {
    /// What `--model` takes.
    pub value: String,
    /// The window's display name.
    pub label: String,
}

pub fn claude_code() -> Result<&'static ModelList, &'static serde_json::Error> {
    static LIST: LazyLock<Result<ModelList, serde_json::Error>> =
        LazyLock::new(|| serde_json::from_str(CLAUDE_CODE));
    LIST.as_ref()
}

pub fn codex() -> Result<&'static ModelList, &'static serde_json::Error> {
    static LIST: LazyLock<Result<ModelList, serde_json::Error>> =
        LazyLock::new(|| serde_json::from_str(CODEX));
    LIST.as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_lists_parse_with_models_and_efforts() {
        for (name, list) in [("claude_code", claude_code()), ("codex", codex())] {
            let list = list.unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(!list.models.is_empty(), "{name} lists no model");
            assert!(!list.efforts.is_empty(), "{name} lists no effort");
            for model in &list.models {
                assert!(
                    !model.value.trim().is_empty() && !model.label.trim().is_empty(),
                    "{name} has a blank model value or label"
                );
            }
        }
    }
}
