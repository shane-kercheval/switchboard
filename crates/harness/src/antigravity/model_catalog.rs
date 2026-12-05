//! The model names and levels shared with Switchboard's pickers.

use std::sync::LazyLock;

use serde::Deserialize;

const TABLE: &str = include_str!("../../../../desktop/src/lib/antigravityModels.json");

#[derive(Deserialize)]
pub struct ModelCatalog {
    pub models: Vec<Model>,
    pub left_out: Vec<UnlistedModel>,
    pub retired: Vec<UnlistedModel>,
}

#[derive(Deserialize)]
pub struct Model {
    pub value: String,
    pub label: String,
    /// `None` means this model takes no effort level.
    pub efforts: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct UnlistedModel {
    #[serde(flatten)]
    pub model: Model,
    pub reason: String,
}

impl ModelCatalog {
    pub fn callable_models(&self) -> impl Iterator<Item = &Model> {
        self.models
            .iter()
            .chain(self.left_out.iter().map(|entry| &entry.model))
    }

    /// Retired models have display labels but take no part in effort validation.
    #[must_use]
    pub fn callable_model(&self, id: &str) -> Option<&Model> {
        self.callable_models().find(|model| model.value == id)
    }

    #[must_use]
    pub fn label(&self, id: &str) -> Option<&str> {
        self.callable_models()
            .chain(self.retired.iter().map(|entry| &entry.model))
            .find(|model| model.value == id)
            .map(|model| model.label.as_str())
    }
}

pub fn catalog() -> Result<&'static ModelCatalog, &'static serde_json::Error> {
    static CATALOG: LazyLock<Result<ModelCatalog, serde_json::Error>> =
        LazyLock::new(|| serde_json::from_str(TABLE));
    CATALOG.as_ref()
}
