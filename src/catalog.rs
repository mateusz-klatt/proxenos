//! D8 snapshot for model and effort annotations in the provider tool list.

use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Value, json};

const EMBEDDED_JSON: &str = include_str!("../data/catalog.json");

static EMBEDDED: LazyLock<Catalog> =
    LazyLock::new(|| serde_json::from_str(EMBEDDED_JSON).expect("valid embedded model catalogue"));

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    #[serde(rename = "schema_version")]
    _schema_version: u32,
    #[serde(rename = "generated_at_epoch_s")]
    _generated_at_epoch_s: u64,
    providers: Vec<ProviderModels>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderModels {
    id: String,
    models: Vec<Model>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Model {
    id: String,
    efforts: Option<Vec<String>>,
}

pub fn annotate(provider: &str, fields: &mut Value) {
    let row = EMBEDDED.providers.iter().find(|row| row.id == provider);
    let (Some(row), Some(model)) = (row, fields.get_mut("model")) else {
        return;
    };
    let ids: Vec<_> = row.models.iter().map(|model| model.id.as_str()).collect();
    let mut description = format!(
        "Example model IDs include {}. The CLI may accept other IDs.",
        ids.join(", ")
    );
    if let Some(note) = model["description"].as_str() {
        description = format!("{note} {description}");
    }
    model["description"] = json!(description);
    model["examples"] = json!(ids);

    if let Some(effort) = fields.get_mut("effort") {
        let pairings: Vec<_> = row
            .models
            .iter()
            .filter_map(|model| {
                let levels = model.efforts.as_ref()?;
                Some(format!("{} ({})", model.id, levels.join(", ")))
            })
            .collect();
        if !pairings.is_empty() {
            effort["description"] = json!(format!(
                "Catalogue effort hints include {}. The CLI decides compatibility.",
                pairings.join(", ")
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{ALL, is_valid_model};

    #[test]
    fn embedded_catalogue_matches_provider_capabilities_and_fits_the_schema_budget() {
        const DESCRIPTION_BUDGET: usize = 2 * 1024;
        assert!(EMBEDDED_JSON.len() < DESCRIPTION_BUDGET);
        assert_eq!(EMBEDDED._schema_version, 1);
        assert!(EMBEDDED._generated_at_epoch_s > 0);

        assert!(
            EMBEDDED
                .providers
                .windows(2)
                .all(|pair| pair[0].id < pair[1].id)
        );
        for row in &EMBEDDED.providers {
            let provider = ALL
                .iter()
                .find(|provider| provider.name == row.id)
                .expect("catalogue provider is declared in providers::ALL");
            assert!(provider.supported_settings(false).contains(&"model"));
            assert!((1..=32).contains(&row.models.len()), "{}", provider.name);
            assert!(row.models.windows(2).all(|pair| pair[0].id < pair[1].id));
            for model in &row.models {
                assert!(is_valid_model(&model.id), "{}", model.id);
                assert_eq!(model.id, model.id.trim());
                if let Some(efforts) = &model.efforts {
                    assert!(!efforts.is_empty(), "{}", model.id);
                    let ordered: Vec<_> = provider
                        .efforts
                        .iter()
                        .copied()
                        .filter(|level| efforts.iter().any(|effort| effort == level))
                        .collect();
                    assert_eq!(*efforts, ordered, "{}", model.id);
                }
            }
            for reply in [false, true] {
                let tool = provider.tool(reply);
                for field in ["model", "effort"] {
                    let description = tool.input_schema["properties"][field]["description"]
                        .as_str()
                        .unwrap_or_default();
                    assert!(
                        description.len() <= DESCRIPTION_BUDGET,
                        "{} {field} description uses {} bytes",
                        tool.name,
                        description.len()
                    );
                }
            }
        }
    }
}
