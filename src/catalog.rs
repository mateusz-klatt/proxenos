//! D8 offline catalogue and user overlay.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, LazyLock};

use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::providers::{ALL, is_valid_model};
use crate::{sessions, state};

const EMBEDDED_JSON: &str = include_str!("../data/catalog.json");
const SCHEMA_VERSION: u32 = 1;
const FILE_LIMIT: u64 = 64 * 1024;
const MAX_MODELS: usize = 32;
const DESCRIPTION_BUDGET: usize = 2 * 1024;
const OMISSION: &str = " More catalogue entries omitted.";

static EMBEDDED: LazyLock<Arc<Catalog>> = LazyLock::new(|| {
    let seed: Embedded =
        serde_json::from_str(EMBEDDED_JSON).expect("valid embedded model catalogue");
    Arc::new(Catalog {
        generated_at_epoch_s: seed.generated_at_epoch_s,
        providers: seed
            .providers
            .into_iter()
            .map(|row| {
                let models = row
                    .models
                    .into_iter()
                    .map(|model| (model.id, model.efforts));
                (
                    row.id,
                    Roster {
                        models: Some(models.collect()),
                        default_model: None,
                    },
                )
            })
            .collect(),
    })
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Embedded {
    #[serde(rename = "schema_version")]
    _schema_version: u32,
    generated_at_epoch_s: u64,
    providers: Vec<EmbeddedProvider>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmbeddedProvider {
    id: String,
    models: Vec<Model>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Model {
    id: String,
    #[serde(default, deserialize_with = "present")]
    efforts: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Overlay {
    schema_version: u32,
    #[serde(default, deserialize_with = "present")]
    generated_at_epoch_s: Option<u64>,
    providers: Vec<OverlayProvider>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OverlayProvider {
    id: String,
    #[serde(default, deserialize_with = "present")]
    default_model: Option<String>,
    #[serde(default)]
    models: Vec<Model>,
}

/// Optional fields can be omitted. When present they must contain the declared value.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

#[derive(Clone, Default)]
struct Roster {
    default_model: Option<String>,
    models: Option<BTreeMap<String, Option<Vec<String>>>>,
}

#[derive(Clone)]
pub struct Catalog {
    generated_at_epoch_s: u64,
    providers: BTreeMap<String, Roster>,
}

pub enum OverlayStatus {
    Missing,
    Current,
    Stale,
    Unconfigured,
    Invalid(&'static str),
}

pub fn load() -> (Arc<Catalog>, OverlayStatus) {
    #[cfg(feature = "test-tools")]
    if let Some(gate) = std::env::var_os("PROXENOS_TEST_CATALOG_LOCK") {
        let file = std::fs::File::open(gate).expect("catalogue test gate exists");
        eprintln!("proxenos: catalogue read waiting on test gate");
        file.lock_shared()
            .expect("catalogue test gate can be locked");
    }

    let embedded = Arc::clone(&EMBEDDED);
    let Some(dir) = state::config_dir() else {
        return (embedded, OverlayStatus::Unconfigured);
    };
    let bytes = match sessions::read_regular_bounded(&dir.join("catalog.json"), FILE_LIMIT) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return (embedded, OverlayStatus::Missing);
        }
        Err(_) => {
            return (
                embedded,
                OverlayStatus::Invalid(
                    "Cannot read catalog.json as a regular file. Symlinks and reparse points at the file are refused.",
                ),
            );
        }
    };
    if bytes.len() as u64 > FILE_LIMIT {
        return (
            embedded,
            OverlayStatus::Invalid("catalog.json exceeds 64 KiB."),
        );
    }
    let Ok(overlay) = serde_json::from_slice::<Overlay>(&bytes) else {
        return (
            embedded,
            OverlayStatus::Invalid("catalog.json does not match the catalogue JSON shape."),
        );
    };
    let stale = overlay
        .generated_at_epoch_s
        .is_some_and(|date| date < embedded.generated_at_epoch_s);
    match embedded.merge(overlay) {
        Ok(catalogue) => {
            let status = if stale {
                OverlayStatus::Stale
            } else {
                OverlayStatus::Current
            };
            (Arc::new(catalogue), status)
        }
        Err(reason) => (embedded, OverlayStatus::Invalid(reason)),
    }
}

impl Catalog {
    fn merge(&self, overlay: Overlay) -> Result<Self, &'static str> {
        if overlay.schema_version != SCHEMA_VERSION {
            return Err("catalog.json uses an unsupported schema version.");
        }
        let mut merged = self.clone();
        let mut providers = BTreeSet::new();
        for row in overlay.providers {
            let Some(provider) = ALL.iter().find(|provider| provider.name == row.id) else {
                return Err("catalog.json names an unknown provider.");
            };
            if !providers.insert(provider.name) {
                return Err("catalog.json repeats a provider ID.");
            }
            if row.default_model.as_deref().is_some_and(|id| !valid_id(id)) {
                return Err("catalog.json contains an invalid default model ID.");
            }

            let roster = merged.providers.entry(row.id).or_default();
            roster.default_model = row.default_model;
            let mut models = BTreeSet::new();
            for model in row.models {
                if !valid_id(&model.id) {
                    return Err("catalog.json contains an invalid model ID.");
                }
                if !models.insert(model.id.clone()) {
                    return Err("catalog.json repeats a model ID within a provider.");
                }
                let levels = match model.efforts {
                    Some(levels) => {
                        let ordered: Vec<_> = provider
                            .efforts
                            .iter()
                            .copied()
                            .filter(|level| levels.iter().any(|effort| effort == level))
                            .map(str::to_owned)
                            .collect();
                        if ordered.len() != levels.len() {
                            return Err(
                                "catalog.json contains unsupported or repeated effort levels.",
                            );
                        }
                        Some(ordered)
                    }
                    None => None,
                };
                let roster_models = roster.models.get_or_insert_with(BTreeMap::new);
                roster_models.insert(model.id, levels);
                if roster_models.len() > MAX_MODELS {
                    return Err("catalog.json would give a provider more than 32 models.");
                }
            }
        }
        Ok(merged)
    }

    pub fn default_model(&self, provider: &str) -> Option<&str> {
        self.providers.get(provider)?.default_model.as_deref()
    }

    pub fn annotate(&self, provider: &str, reply: bool, fields: &mut Value) {
        let default = self.default_model(provider).filter(|_| !reply);
        if let (Some(id), Some(model)) = (default, fields.get_mut("model")) {
            model["description"] = json!(format!("Configured default model is {id}."));
        }
        let models = self
            .providers
            .get(provider)
            .and_then(|row| row.models.as_ref());
        let (Some(models), Some(model)) = (models, fields.get_mut("model")) else {
            return;
        };
        let ids: Vec<_> = models.keys().map(String::as_str).collect();
        let note = model["description"].as_str();
        let reserved = note.map_or(0, |note| if default.is_some() { note.len() + 1 } else { 1 });
        let (mut text, kept) = bounded_hint(
            &ids,
            "Example model IDs include ",
            ". The CLI may accept other IDs.",
            DESCRIPTION_BUDGET - reserved,
        );
        if let Some(note) = note {
            text = format!("{note} {text}");
        }
        model["description"] = json!(text);
        model["examples"] = json!(ids[..kept]);

        if let Some(effort) = fields.get_mut("effort") {
            let pairings: Vec<_> = models
                .iter()
                .filter_map(|(id, levels)| {
                    let levels = levels.as_ref()?;
                    let label = if levels.is_empty() {
                        "no effort".into()
                    } else {
                        levels.join(", ")
                    };
                    Some(format!("{id} ({label})"))
                })
                .collect();
            if !pairings.is_empty() {
                let (description, _) = bounded_hint(
                    &pairings,
                    "Catalogue effort hints include ",
                    ". The CLI decides compatibility.",
                    DESCRIPTION_BUDGET,
                );
                effort["description"] = json!(description);
            }
        }
    }
}

fn valid_id(id: &str) -> bool {
    id == id.trim() && is_valid_model(id)
}

/// Retain the longest prefix of whole entries that leaves room for the omission note.
fn bounded_hint(
    entries: &[impl AsRef<str>],
    prefix: &str,
    suffix: &str,
    budget: usize,
) -> (String, usize) {
    let joined = entries
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(", ");
    let fixed = prefix.len() + suffix.len();
    if fixed + joined.len() <= budget {
        return (format!("{prefix}{joined}{suffix}"), entries.len());
    }
    let mut used = 0;
    let kept = entries
        .iter()
        .enumerate()
        .take_while(|(index, entry)| {
            used += entry.as_ref().len() + if *index == 0 { 0 } else { 2 };
            fixed + used + OMISSION.len() <= budget
        })
        .count();
    let retained = entries[..kept]
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(", ");
    (format!("{prefix}{retained}{suffix}{OMISSION}"), kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalogue_matches_provider_capabilities_and_fits_the_schema_budget() {
        let seed: Embedded = serde_json::from_str(EMBEDDED_JSON).unwrap();
        assert!(EMBEDDED_JSON.len() < DESCRIPTION_BUDGET);
        assert_eq!(seed._schema_version, SCHEMA_VERSION);
        assert!(seed.generated_at_epoch_s > 0);
        assert!(
            seed.providers
                .windows(2)
                .all(|pair| pair[0].id < pair[1].id)
        );
        for row in &seed.providers {
            let provider = ALL
                .iter()
                .find(|provider| provider.name == row.id)
                .expect("catalogue provider is declared in providers::ALL");
            assert!(provider.supported_settings(false).contains(&"model"));
            assert!(
                (1..=MAX_MODELS).contains(&row.models.len()),
                "{}",
                provider.name
            );
            assert!(row.models.windows(2).all(|pair| pair[0].id < pair[1].id));
            for model in &row.models {
                assert!(valid_id(&model.id), "{}", model.id);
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
                let tool = provider.tool(reply, &EMBEDDED);
                let properties = &tool.input_schema["properties"];
                if provider.supported_settings(reply).contains(&"model") {
                    assert_eq!(
                        properties["model"]["examples"].as_array().unwrap().len(),
                        row.models.len()
                    );
                }
                for field in ["model", "effort"] {
                    let description = properties[field]["description"]
                        .as_str()
                        .unwrap_or_default();
                    assert!(
                        description.len() <= DESCRIPTION_BUDGET && !description.ends_with(OMISSION),
                        "{} {field} description uses {} bytes",
                        tool.name,
                        description.len()
                    );
                }
            }
        }
    }
}
