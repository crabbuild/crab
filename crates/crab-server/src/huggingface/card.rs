//! Hub dataset card metadata: `cardData` from the README.md YAML header and
//! the `tags` the Hub derives from it and from the resolved layout.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::{Map, Value};

/// Card keys the Hub lists as `key:value` tags, in the Hub's order.
const PREFIXED: [&str; 9] = [
    "task_categories",
    "task_ids",
    "annotations_creators",
    "language_creators",
    "multilinguality",
    "source_datasets",
    "language",
    "license",
    "size_categories",
];

// File type modalities of the Hub's `dataset-modalities` job.
const IMAGE: &[&str] = &[
    "apng", "avif", "gif", "jpg", "jpeg", "jfif", "pjpeg", "pjp", "png", "svg", "webp", "bmp",
    "ico", "cur", "tif", "tiff",
];
const AUDIO: &[&str] = &[
    "aac", "flac", "mp3", "m4a", "oga", "wav", "weba", "opus", "spx", "wma", "aiff", "ape", "mka",
    "wv", "tak", "ogg",
];
const MULTI_ROW: &[&str] = &["parquet", "csv", "json", "jsonl", "arrow"];

/// The README.md YAML header as a JSON object. `None` when the header is
/// missing, fails to parse, or is not a mapping.
pub(super) fn card_data(readme: &str) -> Option<Map<String, Value>> {
    let mut yaml: serde_yaml::Value = serde_yaml::from_str(header(readme)?).ok()?;
    yaml.apply_merge().ok()?;
    match serde_json::to_value(yaml).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// The header `huggingface_hub` `REGEX_YAML_BLOCK` reads: an opening `---`
/// line, then everything up to the first line that is exactly `---`.
fn header(readme: &str) -> Option<&str> {
    let rest = readme
        .trim_start_matches('\u{feff}')
        .trim_start()
        .strip_prefix("---")?;
    let body = rest.trim_start_matches(['\r', '\n']);
    if body.len() == rest.len() {
        return None;
    }
    body.match_indices(['\r', '\n']).find_map(|(at, _)| {
        let close = body[at..]
            .trim_start_matches(['\r', '\n'])
            .strip_prefix("---")?;
        (close.is_empty() || close.starts_with('\n') || close.starts_with("\r\n"))
            .then(|| &body[..at])
    })
}

/// Bounded catalog facets from the resolved layout and the card already
/// read during discovery. Free-form tags cannot supply a license or format.
pub(crate) fn discovery_tags(readme: Option<&str>, builders: &[&str]) -> Vec<String> {
    let card = readme.and_then(card_data);
    let mut tags = Vec::new();
    let formats: BTreeSet<_> = builders.iter().collect();
    tags.extend(formats.iter().map(|format| format!("format:{format}")));
    if !formats.is_empty() {
        let modes = modalities(card.as_ref(), builders, &[]);
        tags.extend(modes.iter().map(|mode| format!("modality:{mode}")));
    }
    if let Some(card) = card {
        for key in ["license", "language", "task_categories", "size_categories"] {
            let Some(value) = card.get(key) else { continue };
            for value in strings(value).into_iter().take(8) {
                let value = value.trim();
                if !value.is_empty() && value.len() <= 100 && !value.chars().any(char::is_control) {
                    tags.push(format!("{key}:{value}"));
                }
            }
        }
    }
    let mut seen = HashSet::new();
    tags.retain(|tag| seen.insert(tag.clone()));
    tags
}

/// Hub tags: prefixed card values, then `format:`, `modality:` and
/// `library:datasets` when `builders` names a resolved layout, then the
/// card's own `tags`. `files` are every repository file path.
pub(super) fn tags(
    card: Option<&Map<String, Value>>,
    builders: Option<&[&'static str]>,
    files: &[&str],
) -> Vec<String> {
    let values = |key: &str| card.and_then(|card| card.get(key)).map(strings);
    let mut tags = Vec::new();
    for key in PREFIXED {
        for value in values(key).into_iter().flatten() {
            tags.push(format!("{key}:{value}"));
        }
    }
    if let Some(builders) = builders {
        let formats: BTreeSet<_> = builders.iter().collect();
        tags.extend(formats.iter().map(|format| format!("format:{format}")));
        let modalities = modalities(card, builders, files);
        tags.extend(
            modalities
                .iter()
                .map(|modality| format!("modality:{modality}")),
        );
        tags.push("library:datasets".to_owned());
    }
    tags.extend(values("tags").into_iter().flatten().map(str::to_owned));
    let mut seen = HashSet::new();
    tags.retain(|tag| seen.insert(tag.clone()));
    tags
}

/// A card value as tag values: a string, or the strings of a list.
fn strings(value: &Value) -> Vec<&str> {
    match value {
        Value::String(value) => vec![value.as_str()],
        Value::Array(values) => values.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

/// The Hub's modalities from card features and repository file types. The
/// Hub reads features from its Parquet conversion; without card features,
/// a resolved layout is `text` for the text builder and `tabular` otherwise.
fn modalities(
    card: Option<&Map<String, Value>>,
    builders: &[&str],
    files: &[&str],
) -> BTreeSet<&'static str> {
    let mut found = BTreeSet::new();
    let infos = match card.and_then(|card| card.get("dataset_info")) {
        Some(Value::Array(infos)) => infos.iter().collect(),
        Some(info) => vec![info],
        None => Vec::new(),
    };
    for features in infos.iter().filter_map(|info| info.get("features")) {
        feature_modalities(features, &mut found);
    }
    if found.is_empty()
        && let Some(configs) = card
            .and_then(|card| card.get("configs"))
            .and_then(Value::as_array)
    {
        for features in configs.iter().filter_map(|config| config.get("features")) {
            feature_modalities(features, &mut found);
        }
    }
    file_modalities(files, &mut found);
    if found.is_empty() {
        found.insert(if builders.contains(&"text") {
            "text"
        } else {
            "tabular"
        });
    }
    found
}

/// `detect_features_modalities` over the card's YAML feature list.
fn feature_modalities(features: &Value, found: &mut BTreeSet<&'static str>) {
    let mut media = BTreeSet::new();
    visit(features, &mut media);
    let numeric = features.as_array().map_or(0, |columns| {
        columns
            .iter()
            .filter_map(|column| column.get("dtype")?.as_str())
            .filter(|dtype| dtype.contains("int") || dtype.contains("float"))
            .count()
    });
    if numeric >= 2 && !media.contains("image") && !media.contains("audio") {
        found.insert("tabular");
    }
    found.extend(media);
}

/// Visits every type in a YAML feature, where `dtype`, `sequence` and
/// `list` name a type and `image`, `audio` and `translation` keys mark one.
fn visit(value: &Value, found: &mut BTreeSet<&'static str>) {
    match value {
        Value::Array(values) => values.iter().for_each(|value| visit(value, found)),
        Value::Object(map) => {
            for (key, value) in map {
                let named = matches!(key.as_str(), "dtype" | "sequence" | "list" | "large_list");
                let modality = match (key.as_str(), value.as_str()) {
                    (_, Some("string" | "large_string")) if named => Some("text"),
                    (_, Some("image")) if named => Some("image"),
                    (_, Some("audio")) if named => Some("audio"),
                    ("image", _) => Some("image"),
                    ("audio", _) => Some("audio"),
                    ("translation" | "translation_variable_languages", _) => Some("text"),
                    _ => None,
                };
                found.extend(modality);
                if key != "name" {
                    visit(value, found);
                }
            }
        }
        _ => {}
    }
}

/// `detect_modalities_from_filetypes` for image, audio and text files. Types
/// under 10% of media and data files are ignored, and images next to
/// multi-row files need at least ten files, since READMEs embed figures.
fn file_modalities(files: &[&str], found: &mut BTreeSet<&'static str>) {
    let mut counts = BTreeMap::<String, usize>::new();
    for file in files {
        let name = file.rsplit('/').next().unwrap_or(file);
        if let Some((_, extension)) = name.rsplit_once('.') {
            *counts.entry(extension.to_ascii_lowercase()).or_default() += 1;
        }
    }
    let known = |extension: &str| {
        [IMAGE, AUDIO, MULTI_ROW, &["txt"]]
            .iter()
            .any(|set| set.contains(&extension))
    };
    let total: usize = counts
        .iter()
        .filter(|(extension, _)| known(extension))
        .map(|(_, count)| count)
        .sum();
    // Python's `round(0.1 * total)` rounds halves to even.
    let (tenths, rest) = (total / 10, total % 10);
    let minimum = tenths + usize::from(rest > 5 || (rest == 5 && tenths % 2 == 1));
    let multi_row = counts
        .keys()
        .any(|extension| MULTI_ROW.contains(&extension.as_str()));
    for (extension, &count) in &counts {
        let extension = extension.as_str();
        if count < minimum {
            continue;
        }
        if IMAGE.contains(&extension) {
            if count >= if multi_row { 10 } else { 1 } {
                found.insert("image");
            }
        } else if AUDIO.contains(&extension) {
            found.insert("audio");
        } else if extension == "txt" {
            found.insert("text");
        }
    }
}

#[cfg(test)]
#[path = "card_tests.rs"]
mod tests;
