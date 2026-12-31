//! Resolve one immutable Git tree for the catalog, worker, viewer and Python source API.
use std::collections::{BTreeMap, VecDeque};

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
    #[serde(flatten)]
    options: serde_yaml::Mapping,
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

// Default data file patterns of `datasets==5.2.0` `data_files.py`. Inferred
// configurations take splits from the first tier that matches any file and only
// then drop unsupported files, so a tier never falls through to a later one.
const SHARDED: &str = "data/*-[0-9][0-9][0-9][0-9][0-9]-of-[0-9][0-9][0-9][0-9][0-9]*.*";

const SPLIT_KEYWORDS: [(&str, &[&str]); 3] = [
    ("train", &["train", "training"]),
    ("validation", &["validation", "valid", "dev", "val"]),
    ("test", &["test", "testing", "eval", "evaluation"]),
];

const KEYWORD_DIRECTORIES: [&str; 4] = [
    "**/{keyword}/**",
    "**/{keyword}[-._ 0-9]*/**",
    "**/*[-._ 0-9]{keyword}/**",
    "**/*[-._ 0-9]{keyword}[-._ 0-9]*/**",
];

const KEYWORD_FILES: [&str; 2] = ["**/{keyword}[-._ 0-9]*", "**/*[-._ 0-9]{keyword}[-._ 0-9]*"];

const FILES_TO_IGNORE: [&str; 6] = [
    "README.md",
    "config.json",
    "dataset_info.json",
    "dataset_infos.json",
    "dataset_dict.json",
    "dummy_data.zip",
];

type Tier = Vec<(&'static str, Vec<String>)>;

fn tiers() -> [Tier; 5] {
    let keywords = |bases: &[&str]| {
        SPLIT_KEYWORDS
            .iter()
            .map(|(split, words)| {
                let patterns = words
                    .iter()
                    .flat_map(|word| {
                        bases
                            .iter()
                            .map(move |base| base.replace("{keyword}", word))
                    })
                    .collect();
                (*split, patterns)
            })
            .collect()
    };
    [
        vec![("logs", vec!["**/*.eval".into()])],
        vec![(
            "test",
            vec!["**/task.toml".into(), "**/instruction.md".into()],
        )],
        keywords(&KEYWORD_DIRECTORIES),
        keywords(&KEYWORD_FILES),
        vec![("train", vec!["**".into()])],
    ]
}

/// Splits of an inferred configuration from paths relative to its directory,
/// with files in pattern order and repeats, like `DataFilesList.from_patterns`.
fn inferred<'a>(locals: &[&'a str]) -> Result<Vec<(String, Vec<&'a str>)>, Problem> {
    let mut shards = BTreeMap::<&str, Vec<&str>>::new();
    for &local in locals.iter().filter(|local| resolves(SHARDED, local)) {
        let name = shard_split(local).ok_or(Problem::Layout(
            "Name generated data/<split>-NNNNN-of-NNNNN files with letters, digits, underscores and dots.",
        ))?;
        shards.entry(name).or_default().push(local);
    }
    if !shards.is_empty() {
        let mut splits = Vec::new();
        for name in ["train", "validation", "test"] {
            if let Some(files) = shards.remove(name) {
                splits.push((name.to_owned(), files));
            }
        }
        splits.extend(
            shards
                .into_iter()
                .map(|(name, files)| (name.to_owned(), files)),
        );
        return Ok(splits);
    }
    for tier in tiers() {
        let splits: Vec<_> = tier
            .into_iter()
            .filter_map(|(name, patterns)| {
                let files: Vec<_> = patterns
                    .iter()
                    .flat_map(|pattern| {
                        locals
                            .iter()
                            .copied()
                            .filter(|local| resolves(pattern, local))
                    })
                    .collect();
                (!files.is_empty()).then(|| (name.to_owned(), files))
            })
            .collect();
        if !splits.is_empty() {
            return Ok(splits);
        }
    }
    Ok(Vec::new())
}

// `string_to_dict` reads the split with a greedy `(.+)` before
// `-NNNNN-of-NNNN`, then `load_dataset` rejects names that are not `\w+(\.\w+)*`.
fn shard_split(local: &str) -> Option<&str> {
    let base = local.strip_prefix("data/")?.as_bytes();
    let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    let at = (1..base.len()).rev().find(|&i| {
        base.get(i..i + 14).is_some_and(|tail| {
            tail[0] == b'-' && digits(&tail[1..6]) && &tail[6..10] == b"-of-" && digits(&tail[10..])
        })
    })?;
    let name = local.get(5..5 + at)?;
    name.split('.')
        .all(|part| !part.is_empty() && part.chars().all(|c| c == '_' || c.is_alphanumeric()))
        .then_some(name)
}

fn matches(pattern: &str, path: &str) -> bool {
    gix_glob::wildmatch(
        pattern.as_bytes().into(),
        path.as_bytes().into(),
        gix_glob::wildmatch::Mode::NO_MATCH_SLASH_LITERAL,
    )
}

// `resolve_pattern` drops FILES_TO_IGNORE names unless the pattern names the
// file, and paths with more hidden parts or `__` parent directories than the
// pattern spells out. Path and pattern share any data_dir prefix.
fn resolves(pattern: &str, path: &str) -> bool {
    let name = basename(path);
    matches(pattern, path)
        && (!FILES_TO_IGNORE.contains(&name) || basename(pattern) == name)
        && special(parent(path)) == special(parent(pattern))
        && hidden(path) == hidden(pattern)
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn hidden(path: &str) -> usize {
    path.split('/')
        .filter(|part| part.starts_with('.') && !part.bytes().all(|b| b == b'.'))
        .count()
}

fn special(dir: &str) -> usize {
    dir.split('/').filter(|part| part.starts_with("__")).count()
}

// `resolve_pattern` keeps a file when any suffix of its name is an allowed
// extension, so `a.csv.gz` is CSV and `a.CSV` is not. These are the
// `BUILDER_EXTENSIONS` of the Supported_Formats.
fn supported(path: &str) -> bool {
    basename(path).split('.').skip(1).any(|suffix| {
        matches!(
            suffix,
            "parquet" | "csv" | "tsv" | "json" | "jsonl" | "ndjson" | "txt" | "arrow"
        )
    })
}

// `_ALL_ALLOWED_EXTENSIONS` of `datasets==5.2.0`, which filters card
// `data_files`. Folder formats also match in upper case. Crab keeps every file
// `load_dataset` keeps, so a split with an unsupported format stays visible.
const BUILDER_EXTENSIONS: &[&str] = &[
    "csv",
    "tsv",
    "json",
    "jsonl",
    "ndjson",
    "parquet",
    "geoparquet",
    "gpq",
    "arrow",
    "txt",
    "conll",
    "conllu",
    "tar",
    "xml",
    "hdf5",
    "h5",
    "eval",
    "toml",
    "md",
    "lance",
    "tsfile",
    "vortex",
    "fa",
    "fasta",
    "fna",
    "ffn",
    "faa",
    "frn",
    "afa",
    "gb",
    "gbk",
    "genbank",
    "fq",
    "fastq",
    "cif",
    "mmcif",
    "zip",
    "idx",
    "manifest",
    "txn",
];

const FOLDER_EXTENSIONS: &[&str] = &[
    "pdb", "ent", "blp", "bmp", "dib", "bufr", "cur", "pcx", "dcx", "dds", "ps", "eps", "fit",
    "fits", "fli", "flc", "ftc", "ftu", "gbr", "gif", "grib", "png", "apng", "jp2", "j2k", "jpc",
    "jpf", "jpx", "j2c", "icns", "ico", "im", "iim", "tif", "tiff", "jfif", "jpe", "jpg", "jpeg",
    "mpg", "mpeg", "msp", "pcd", "pxr", "pbm", "pgm", "ppm", "pnm", "psd", "bw", "rgb", "rgba",
    "sgi", "ras", "tga", "icb", "vda", "vst", "webp", "wmf", "emf", "xbm", "xpm", "aiff", "au",
    "avr", "caf", "flac", "htk", "svx", "mat4", "mat5", "mpc2k", "ogg", "paf", "pvf", "raw",
    "rf64", "sd2", "sds", "ircam", "voc", "w64", "wav", "nist", "wavex", "wve", "xi", "mp3",
    "opus", "3gp", "3g2", "avi", "asf", "flv", "mp4", "mov", "m4v", "mkv", "webm", "f4v", "wmv",
    "wma", "ogm", "mxf", "nut", "glb", "gltf", "ply", "stl", "pdf", "nii",
];

fn loadable(path: &str) -> bool {
    basename(path).split('.').skip(1).any(|suffix| {
        BUILDER_EXTENSIONS.contains(&suffix)
            || FOLDER_EXTENSIONS.iter().any(|ext| {
                suffix.eq_ignore_ascii_case(ext)
                    && (suffix == *ext || !suffix.bytes().any(|b| b.is_ascii_lowercase()))
            })
    })
}

// fsspec globs read classes like fnmatch: `^` is a member and a `[` without a
// `]` in its component is literal. wildmatch negates on `^` and spans or fails
// on such a `[`, so escape both to keep card globs matching the Hub's files.
// wildmatch still matches bytes, so `?` and classes miss non-ASCII characters.
fn fnmatch_classes(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        i += 1;
        if c != '[' {
            out.push(c);
            continue;
        }
        let start = i + usize::from(chars.get(i) == Some(&'!'));
        // A class never spans path components, and its first member may be `]`.
        let close = chars
            .get(start)
            .filter(|&&c| c != '/')
            .and_then(|_| {
                chars[start + 1..]
                    .iter()
                    .position(|&c| c == ']' || c == '/')
            })
            .map(|at| start + 1 + at)
            .filter(|&at| chars[at] == ']');
        let Some(close) = close else {
            out.push_str("\\[");
            continue;
        };
        let members = &chars[start..close];
        let mut class = String::new();
        let push = |class: &mut String, c: char| {
            if c == '^' {
                class.push('\\');
            }
            class.push(c);
        };
        let mut j = 0;
        while let Some(&member) = members.get(j) {
            match (members.get(j + 1), members.get(j + 2)) {
                // fnmatch drops a reversed range; wildmatch would match its start.
                (Some('-'), Some(&end)) => {
                    if member <= end {
                        push(&mut class, member);
                        class.push('-');
                        push(&mut class, end);
                    }
                    j += 3;
                }
                _ => {
                    push(&mut class, member);
                    j += 1;
                }
            }
        }
        let negated = start > i;
        out.push_str(&match (class.is_empty(), negated) {
            // An empty fnmatch class matches nothing, or any one character when
            // negated. wildmatch never matches `/` with a class.
            (true, false) => "[/]".to_owned(),
            (true, true) => "?".to_owned(),
            (false, _) => format!("[{}{class}]", if negated { "!" } else { "" }),
        });
        i = close + 1;
    }
    out
}

fn mapping_path(dir: &str, path: &str) -> Result<String, Problem> {
    let path = fnmatch_classes(relative(path)?);
    Ok(if dir.is_empty() {
        path
    } else {
        format!("{dir}/{path}")
    })
}

fn relative(path: &str) -> Result<&str, Problem> {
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
    Ok(path)
}

struct Plan {
    name: String,
    dir: String,
    mappings: Vec<(String, Vec<String>)>,
    options: serde_yaml::Mapping,
}

impl Plan {
    fn new(config: Config) -> Result<Self, Problem> {
        let dir = match config.data_dir.as_deref() {
            None | Some(".") => String::new(),
            Some(dir) => relative(dir.trim_end_matches('/'))?.to_owned(),
        };
        let entries = match config.data_files {
            Some(Files::Paths(path)) => vec![Mapping {
                split: "train".into(),
                path,
            }],
            Some(Files::Splits(splits)) => splits,
            None => Vec::new(),
        };
        let mut mappings: Vec<(String, Vec<String>)> = Vec::new();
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
            if mappings.iter().any(|(name, _)| *name == entry.split) {
                return Err(Problem::Layout("Name each README data_files split once."));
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
            options: config.options,
        })
    }

    /// The path relative to `data_dir`, or `None` outside it.
    fn local<'a>(&self, path: &'a str) -> Option<&'a str> {
        if self.dir.is_empty() {
            return Some(path);
        }
        path.strip_prefix(self.dir.as_str())?.strip_prefix('/')
    }

    /// Whether to list `folder`, given the blob paths listed so far.
    fn visit(&self, folder: &str, paths: &[String]) -> bool {
        if self.mappings.is_empty() {
            if self.dir == folder || self.dir.starts_with(&format!("{folder}/")) {
                return true;
            }
            let Some(local) = self.local(folder) else {
                return false;
            };
            // Default patterns spell out no hidden or `__` part, so nothing
            // below such a directory can resolve.
            if hidden(local) > 0 || special(local) > 0 {
                return false;
            }
            // Any other tree can hold files of a keyword or `**` tier. Sharded
            // files sit directly in `data/`, which is listed first, and decide
            // the splits alone, so stop listing once one is found.
            return !paths
                .iter()
                .filter_map(|path| self.local(path))
                .any(|local| resolves(SHARDED, local));
        }
        // Hidden and `__` parts only accumulate with depth, so skip trees that
        // already hold more than a pattern requests instead of listing them.
        self.mappings
            .iter()
            .flat_map(|(_, paths)| paths)
            .filter(|pattern| {
                hidden(folder) <= hidden(pattern) && special(folder) <= special(parent(pattern))
            })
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
            let locals: Vec<_> = paths.iter().filter_map(|path| self.local(path)).collect();
            let groups: Vec<(String, Vec<String>)> = inferred(&locals)?
                .into_iter()
                .map(|(name, files)| {
                    let files = files
                        .into_iter()
                        .filter(|local| supported(local))
                        .map(|local| {
                            if self.dir.is_empty() {
                                local.to_owned()
                            } else {
                                format!("{}/{local}", self.dir)
                            }
                        })
                        .collect();
                    (name, files)
                })
                .collect();
            // load_dataset fails when any inferred split has no supported file,
            // instead of listing the others.
            if groups.iter().any(|(_, files)| !files.is_empty())
                && groups.iter().any(|(_, files)| files.is_empty())
            {
                return Err(Problem::Layout(
                    "An inferred split has no supported dataset files. Move other files out of split-named paths or declare configs in README.md.",
                ));
            }
            for (name, files) in groups.into_iter().filter(|(_, files)| !files.is_empty()) {
                splits.push(split(name, files)?);
            }
        } else {
            for (name, patterns) in self.mappings {
                let missing = Problem::Layout(
                    "A README data_files path matched no supported files. Check the glob and data_dir at this commit.",
                );
                let mut files = Vec::new();
                for pattern in patterns {
                    let before = files.len();
                    files.extend(
                        paths
                            .iter()
                            .filter(|path| resolves(&pattern, path) && loadable(path))
                            .cloned(),
                    );
                    // `DataFilesPatternsList.resolve` only fails for a literal
                    // path; a glob that matches nothing adds no files.
                    if files.len() == before && !pattern.contains(['*', '?', '[']) {
                        return Err(missing);
                    }
                }
                // Crab cannot list a split without files to convert.
                if files.is_empty() {
                    return Err(missing);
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
            options: self.options,
            splits,
        })
    }
}

// Mixed or unknown formats stay listed. `Manifest::splits` reports them as
// `unsupported_dataset_format` instead of hiding the configuration.
fn split(name: String, files: Vec<String>) -> Result<Split, Problem> {
    if files.len() > 128 {
        return Err(Problem::Layout(TOO_LARGE));
    }
    Ok(Split {
        name,
        source: Source::Inline(Inline {
            files,
            extra: Default::default(),
        }),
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

// `MetadataConfigs.get_default_config_name`: a sole configuration, one named
// `default`, or one with `default: true` is the default, and two conflict.
fn default_first(mut configs: Vec<Config>) -> Result<Vec<Config>, Problem> {
    let default = |c: &Config| c.default || c.config_name == "default";
    if configs.len() > 1 && configs.iter().filter(|c| default(c)).count() > 1 {
        return Err(Problem::Layout(
            "Only one README dataset configuration can be the default.",
        ));
    }
    configs.sort_by_key(|c| !default(c));
    Ok(configs)
}

pub(super) async fn resolve(
    snapshot: &RemoteGitSnapshot,
    op: &OperationContext,
) -> Result<Manifest, Problem> {
    if let Some(raw) = text(snapshot, MANIFEST, op).await? {
        return Manifest::parse(&raw);
    }
    let readme = text(snapshot, README, op).await?;
    let mut manifest = from_readme(snapshot, op, readme.as_deref()).await?;
    manifest.readme = readme;
    Ok(manifest)
}

/// The root README.md, read once, and the layout this snapshot resolves.
/// The outer error is a README storage failure; layout problems, including
/// an unreadable README, stay in the inner result.
pub(super) async fn with_card(
    snapshot: &RemoteGitSnapshot,
    op: &OperationContext,
) -> Result<(Option<String>, Result<Manifest, Problem>), Problem> {
    let readme = match text(snapshot, README, op).await {
        Ok(readme) => Ok(readme),
        Err(Problem::Layout(message)) => Err(message),
        Err(problem) => return Err(problem),
    };
    let manifest = match (text(snapshot, MANIFEST, op).await, &readme) {
        (Ok(Some(raw)), _) => Manifest::parse(&raw),
        (Ok(None), Ok(readme)) => from_readme(snapshot, op, readme.as_deref()).await,
        (Ok(None), Err(message)) => Err(Problem::Layout(message)),
        (Err(problem), _) => Err(problem),
    };
    Ok((readme.ok().flatten(), manifest))
}

async fn from_readme(
    snapshot: &RemoteGitSnapshot,
    op: &OperationContext,
    readme: Option<&str>,
) -> Result<Manifest, Problem> {
    let configs = configs(readme.unwrap_or_default())?;
    let explicit = configs.is_some();
    let configs = configs.unwrap_or_else(|| {
        vec![Config {
            config_name: "default".into(),
            default: true,
            data_dir: None,
            data_files: None,
            options: Default::default(),
        }]
    });
    let plans = default_first(configs)?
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

    // Discovery runs on ordinary repositories too, so never stat a data blob and
    // list at most 32 trees. Plans decide at dequeue time, after earlier
    // listings, so a sharded `data/` stops further listing for inferred plans.
    let mut pending = VecDeque::from([(GitPath::root(), String::new())]);
    let mut directories = 0;
    let mut paths = Vec::new();
    let mut remaining = 5000;
    while let Some((dir, folder)) = pending.pop_front() {
        if !folder.is_empty() && !plans.iter().any(|p| p.visit(&folder, &paths)) {
            continue;
        }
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
            let Ok(path) = std::str::from_utf8(entry.path.as_bytes()).map(str::to_owned) else {
                continue;
            };
            match entry.kind {
                EntryKind::Tree if basename(&path) == "data" => {
                    pending.push_front((entry.path, path))
                }
                EntryKind::Tree => pending.push_back((entry.path, path)),
                // Tier selection sees unsupported files too; resolve filters them.
                EntryKind::Blob => paths.push(path),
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
        readme: None,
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
#[path = "discovery_tests.rs"]
mod tests;
