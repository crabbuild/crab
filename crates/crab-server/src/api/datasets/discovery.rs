//! Resolve one immutable Git tree for the catalog, worker, viewer and Python source API.
use std::collections::BTreeMap;

use crab_remote_git::{PageRequest, RemoteGitSnapshot};

use super::*;

const README: &str = "README.md";
const TOO_LARGE: &str = "Dataset discovery exceeds its limits. Declare the split in crab-datasets.json using a version-2 inventory for large Parquet collections.";

#[derive(Deserialize)]
struct Card {
    configs: Option<Vec<Config>>,
}

#[derive(Deserialize)]
struct Config {
    config_name: String,
    #[serde(default)]
    default: bool,
    data_dir: Option<String>,
    data_files: Option<Files>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Files {
    Paths(Paths),
    Splits(Vec<Mapping>),
}

#[derive(Deserialize)]
struct Mapping {
    split: String,
    path: Paths,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Paths {
    One(String),
    Many(Vec<String>),
}

fn configs(readme: &str) -> Result<Option<Vec<Config>>, Problem> {
    let mut lines = readme.trim_start_matches('\u{feff}').lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Ok(None);
    }
    let mut yaml = String::new();
    for line in lines {
        if line.trim_end() == "---" {
            if !yaml.lines().any(|line| line.starts_with("configs:")) {
                return Ok(None);
            }
            let card: Card = serde_yaml::from_str(&yaml).map_err(Problem::Card)?;
            return match card.configs {
                Some(list) if !list.is_empty() => Ok(Some(list)),
                _ => Err(Problem::Layout(
                    "Add a named configuration to README.md configs.",
                )),
            };
        }
        yaml.push_str(line);
        yaml.push('\n');
    }
    if yaml.lines().any(|line| line.starts_with("configs:")) {
        return Err(Problem::Layout(
            "Close the README.md dataset metadata with ---.",
        ));
    }
    Ok(None)
}

// The datasets library gives generated data/<split>-NNNNN-of-NNNNN files
// precedence over keyword matches, including custom splits like "holdout".
fn shard_split(local: &str) -> Option<&str> {
    let stem = local.strip_prefix("data/")?.rsplit_once('.')?.0;
    let (prefix, count) = stem.rsplit_once("-of-")?;
    let (name, ordinal) = prefix.rsplit_once('-')?;
    let digits = |s: &str| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit());
    (digits(count)
        && digits(ordinal)
        && name
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c == '_' || c.is_alphanumeric())))
    .then_some(name)
}

fn keyword(name: &str) -> Option<&'static str> {
    name.split(|c: char| "-._ ".contains(c) || c.is_ascii_digit())
        .find_map(|word| match word.to_ascii_lowercase().as_str() {
            "train" | "training" => Some("train"),
            "dev" | "val" | "valid" | "validation" => Some("validation"),
            "test" | "testing" | "eval" | "evaluation" => Some("test"),
            _ => None,
        })
}

fn matches(pattern: &str, path: &str) -> bool {
    gix_glob::wildmatch(
        pattern.as_bytes().into(),
        path.as_bytes().into(),
        gix_glob::wildmatch::Mode::NO_MATCH_SLASH_LITERAL,
    )
}

fn supported(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "parquet" | "csv" | "tsv" | "json" | "jsonl" | "ndjson"
        )
    })
}

fn mapping_path(dir: &str, path: &str) -> Result<String, Problem> {
    let path = path.strip_prefix("./").unwrap_or(path);
    if path.is_empty()
        || path.starts_with('/')
        || path.contains(['\\', ':'])
        || path
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
        || path.len() > 1024
        || path.matches('*').count() > 16
    {
        return Err(Problem::Layout(
            "Use repository-relative data_files paths without parent directories or URLs.",
        ));
    }
    Ok(if dir.is_empty() {
        path.to_owned()
    } else {
        format!("{dir}/{path}")
    })
}

struct Plan {
    name: String,
    dir: String,
    mappings: Vec<(String, Vec<String>)>,
}

impl Plan {
    fn new(config: Config) -> Result<Self, Problem> {
        let dir = match config.data_dir.as_deref() {
            None | Some(".") => String::new(),
            Some(dir) => mapping_path("", dir.trim_end_matches('/'))?,
        };
        let entries = match config.data_files {
            Some(Files::Paths(path)) => vec![Mapping {
                split: "train".into(),
                path,
            }],
            Some(Files::Splits(splits)) => splits,
            None => Vec::new(),
        };
        let mut mappings = Vec::new();
        for entry in entries {
            let paths = match entry.path {
                Paths::One(path) => vec![path],
                Paths::Many(paths) => paths,
            };
            if paths.is_empty() {
                return Err(Problem::Layout(
                    "Each README split needs at least one path.",
                ));
            }
            let patterns = paths
                .iter()
                .map(|p| mapping_path(&dir, p))
                .collect::<Result<_, _>>()?;
            mappings.push((entry.split, patterns));
        }
        Ok(Self {
            name: config.config_name,
            dir,
            mappings,
        })
    }

    fn visit(&self, folder: &str) -> bool {
        if self.mappings.is_empty() {
            if !self.dir.is_empty() {
                if self.dir == folder || self.dir.starts_with(&format!("{folder}/")) {
                    return true;
                }
                if !folder.starts_with(&format!("{}/", self.dir)) {
                    return false;
                }
            }
            let leaf = folder.rsplit('/').next().unwrap_or(folder);
            return leaf == "data" || keyword(leaf).is_some();
        }
        self.mappings
            .iter()
            .flat_map(|(_, paths)| paths)
            .any(|pattern| {
                let mut parts = pattern.split('/');
                for component in folder.split('/') {
                    match parts.next() {
                        Some("**") => return true,
                        Some(part) if matches(part, component) => (),
                        _ => return false,
                    }
                }
                parts.next().is_some()
            })
    }

    fn resolve(self, paths: &[String], explicit: bool) -> Result<Configuration, Problem> {
        let mut splits = Vec::new();
        if self.mappings.is_empty() {
            let mut groups = BTreeMap::<&str, Vec<String>>::new();
            let mut generated = BTreeMap::<&str, Vec<String>>::new();
            let mut unnamed = Vec::new();
            let prefix = format!("{}/", self.dir);
            for path in paths {
                let local = if self.dir.is_empty() {
                    path.as_str()
                } else if let Some(local) = path.strip_prefix(&prefix) {
                    local
                } else {
                    continue;
                };
                if !supported(local) {
                    continue;
                }
                if let Some(name) = shard_split(local) {
                    generated.entry(name).or_default().push(path.clone());
                } else if let Some(name) = local.split('/').find_map(keyword) {
                    groups.entry(name).or_default().push(path.clone());
                } else if explicit || parquet_path(local) {
                    unnamed.push(path.clone());
                }
            }
            if !generated.is_empty() {
                groups = generated;
            }
            // Unnamed files form a train split only when no split names matched.
            if groups.is_empty() && !unnamed.is_empty() {
                groups.insert("train", unnamed);
            }
            for name in ["train", "validation", "test"] {
                if let Some(files) = groups.remove(name) {
                    splits.push(split(name.into(), files)?);
                }
            }
            for (name, files) in groups {
                splits.push(split(name.into(), files)?);
            }
        } else {
            for (name, patterns) in self.mappings {
                let mut files = Vec::new();
                for pattern in patterns {
                    let before = files.len();
                    files.extend(paths.iter().filter(|path| matches(&pattern, path)).cloned());
                    if files.len() == before {
                        return Err(Problem::Layout(
                            "A README data_files path matched no supported files. Check the glob and data_dir at this commit.",
                        ));
                    }
                }
                splits.push(split(name, files)?);
            }
        }
        if splits.is_empty() {
            return Err(if explicit {
                Problem::Layout(
                    "No supported dataset files in this configuration. Check data_dir and data_files.",
                )
            } else {
                crab_remote_git::Error::PathNotFound.into()
            });
        }
        Ok(Configuration {
            name: self.name,
            splits,
        })
    }
}

fn split(name: String, files: Vec<String>) -> Result<Split, Problem> {
    if files.len() > 128 {
        return Err(Problem::Layout(TOO_LARGE));
    }
    if index::format(&files).is_none() {
        return Err(Problem::Layout(
            "Group files in README.md by split. Each split needs one CSV, TSV, JSON or JSON Lines file, or up to 128 Parquet shards.",
        ));
    }
    Ok(Split {
        name,
        source: Source::Inline(Inline { files }),
    })
}

async fn text(
    snapshot: &RemoteGitSnapshot,
    path: &str,
    op: &OperationContext,
) -> Result<Option<String>, Problem> {
    let invalid = || {
        if path == README {
            Problem::Layout(
                "Use a UTF-8 README.md that fits the inline preview limit, or add crab-datasets.json.",
            )
        } else {
            Problem::Manifest(None)
        }
    };
    let meta = match snapshot.blob_metadata(&dataset_path(path)?, op).await {
        Err(crab_remote_git::Error::PathNotFound) => return Ok(None),
        other => other?,
    };
    if meta.kind != EntryKind::Blob
        || meta.classification != ContentClassification::OrdinaryGit
        || meta.git_size > representation::MAX_INLINE_TEXT_BYTES as u64
    {
        return Err(invalid());
    }
    let object = op.read_object(meta.oid).await?;
    Ok(Some(
        std::str::from_utf8(&object.data)
            .map_err(|_| invalid())?
            .to_owned(),
    ))
}

pub(super) async fn resolve(
    snapshot: &RemoteGitSnapshot,
    op: &OperationContext,
) -> Result<Manifest, Problem> {
    if let Some(raw) = text(snapshot, MANIFEST, op).await? {
        return Manifest::parse(&raw);
    }
    let readme = text(snapshot, README, op).await?;
    let configs = configs(readme.as_deref().unwrap_or_default())?;
    let explicit = configs.is_some();
    let mut configs = configs.unwrap_or_else(|| {
        vec![Config {
            config_name: "default".into(),
            default: true,
            data_dir: None,
            data_files: None,
        }]
    });
    if configs.iter().filter(|c| c.default).count() > 1 {
        return Err(Problem::Layout(
            "Only one README dataset configuration can be the default.",
        ));
    }
    configs.sort_by_key(|c| (!c.default, c.config_name != "default"));
    let plans = configs
        .into_iter()
        .map(Plan::new)
        .collect::<Result<Vec<_>, _>>()?;
    if plans.len() > 64
        || plans
            .iter()
            .flat_map(|p| &p.mappings)
            .map(|(_, v)| v.len())
            .sum::<usize>()
            > 256
    {
        return Err(Problem::Layout(TOO_LARGE));
    }

    // Only open relevant Git trees. Discovery runs on ordinary repositories too,
    // so never stat each data blob or recursively traverse unrelated directories.
    let mut pending = vec![GitPath::root()];
    let mut directories = 0;
    let mut paths = Vec::new();
    let mut remaining = 5000;
    while let Some(dir) = pending.pop() {
        directories += 1;
        if directories > 32 || remaining == 0 {
            return Err(Problem::Layout(TOO_LARGE));
        }
        let page = snapshot
            .list_directory(&dir, &PageRequest::new(remaining, None)?, op)
            .await?;
        if page.next.is_some() {
            return Err(Problem::Layout(TOO_LARGE));
        }
        remaining -= page.items.len();
        for entry in page.items {
            let Ok(path) = std::str::from_utf8(entry.path.as_bytes()) else {
                continue;
            };
            if path.split('/').any(|s| s.starts_with('.')) {
                continue;
            }
            match entry.kind {
                EntryKind::Tree if plans.iter().any(|p| p.visit(path)) => pending.push(entry.path),
                EntryKind::Blob if explicit || supported(path) => paths.push(path.to_owned()),
                _ => (),
            }
        }
    }
    paths.sort();
    let configurations = plans
        .into_iter()
        .map(|p| p.resolve(&paths, explicit))
        .collect::<Result<_, _>>()?;
    Manifest {
        version: 1,
        card: readme.map(|_| README.to_owned()),
        configurations,
        definition: if explicit {
            Definition::Readme
        } else {
            Definition::Layout
        },
    }
    .validate()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readme_patterns_preserve_declared_order_within_a_config() {
        let yaml = "---\r\nconfigs:\r\n- config_name: en\r\n  data_dir: reviews\r\n  data_files:\r\n  - split: holdout\r\n    path: [last.parquet, 'test/*.parquet']\r\n---\r\n# Card";
        let plan = Plan::new(configs(yaml).unwrap().unwrap().remove(0)).unwrap();
        assert!(plan.visit("reviews/test"));
        assert!(!plan.visit("reviews/private"));
        let paths = [
            "reviews/test/a.parquet",
            "reviews/test/b.parquet",
            "reviews/last.parquet",
        ]
        .map(String::from);
        let config = plan.resolve(&paths, true).unwrap();
        let Source::Inline(ref source) = config.splits[0].source else {
            panic!("expected inline files")
        };
        assert_eq!(
            source.files,
            [paths[2].clone(), paths[0].clone(), paths[1].clone()]
        );
    }

    #[test]
    fn generated_shards_preserve_custom_splits_and_ignore_other_files() {
        let plan = Plan {
            name: "default".into(),
            dir: String::new(),
            mappings: Vec::new(),
        };
        let files = [
            "data/holdout-00000-of-00001.parquet",
            "data/train-00000-of-00001.parquet",
            "test.json",
        ]
        .map(String::from);
        let config = plan.resolve(&files, false).unwrap();
        assert_eq!(
            config
                .splits
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["train", "holdout"]
        );
    }

    #[test]
    fn invalid_explicit_mappings_never_infer_a_different_split() {
        for mapping in [
            "../train.csv",
            "https://example.org/train.csv",
            "missing-*.csv",
            "[]",
        ] {
            let yaml =
                format!("---\nconfigs:\n- config_name: default\n  data_files: {mapping}\n---");
            let cfg = configs(&yaml).unwrap().unwrap().remove(0);
            assert!(
                Plan::new(cfg)
                    .and_then(|p| p.resolve(&["train.csv".into()], true))
                    .is_err(),
                "{mapping}"
            );
        }
    }
}
