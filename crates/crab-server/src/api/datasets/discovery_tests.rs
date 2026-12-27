use super::*;

#[test]
fn readme_patterns_preserve_declared_order_within_a_config() {
    let yaml = "---\r\nconfigs:\r\n- config_name: en\r\n  data_dir: reviews\r\n  data_files:\r\n  - split: holdout\r\n    path: [last.parquet, 'test/*.parquet']\r\n---\r\n# Card";
    let plan = Plan::new(configs(yaml).unwrap().unwrap().remove(0)).unwrap();
    assert!(plan.visit("reviews/test", &[]));
    assert!(!plan.visit("reviews/private", &[]));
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
        options: Default::default(),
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
        let yaml = format!("---\nconfigs:\n- config_name: default\n  data_files: {mapping}\n---");
        let cfg = configs(&yaml).unwrap().unwrap().remove(0);
        assert!(
            Plan::new(cfg)
                .and_then(|p| p.resolve(&["train.csv".into()], true))
                .is_err(),
            "{mapping}"
        );
    }
}

/// Test-only port of the default data file patterns in `datasets==5.2.0`
/// `src/datasets/data_files.py`, with fsspec>=2023.12 glob semantics. The
/// discovery property tests compare `Plan::resolve` against it, so keep it a
/// literal port rather than a copy of the production rules.
mod reference {
    use regex::Regex;

    const SPLIT_PATTERN_SHARDED: &str =
        "data/{split}-[0-9][0-9][0-9][0-9][0-9]-of-[0-9][0-9][0-9][0-9][0-9]*.*";
    const DEFAULT_SPLITS: [&str; 3] = ["train", "validation", "test"];
    const SPLIT_KEYWORDS: [(&str, &[&str]); 3] = [
        ("train", &["train", "training"]),
        ("validation", &["validation", "valid", "dev", "val"]),
        ("test", &["test", "testing", "eval", "evaluation"]),
    ];
    const NON_WORDS_CHARS: &str = "-._ 0-9";
    const KEYWORDS_IN_FILENAME_BASE_PATTERNS: [&str; 2] =
        ["**/{keyword}[{sep}]*", "**/*[{sep}]{keyword}[{sep}]*"];
    const KEYWORDS_IN_DIR_NAME_BASE_PATTERNS: [&str; 4] = [
        "**/{keyword}/**",
        "**/{keyword}[{sep}]*/**",
        "**/*[{sep}]{keyword}/**",
        "**/*[{sep}]{keyword}[{sep}]*/**",
    ];
    const FILES_TO_IGNORE: [&str; 6] = [
        "README.md",
        "config.json",
        "dataset_info.json",
        "dataset_infos.json",
        "dummy_data.zip",
        "dataset_dict.json",
    ];
    /// The tabular subset of `_EXTENSION_TO_MODULE` that Crab supports.
    pub(super) const ALLOWED_EXTENSIONS: [&str; 8] = [
        ".parquet", ".csv", ".tsv", ".json", ".jsonl", ".ndjson", ".txt", ".arrow",
    ];

    /// A `load_dataset` failure for the tree.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Failure {
        /// `EmptyDatasetError`: no default pattern matched any file.
        Empty,
        /// `ValueError`: a sharded split name does not match `_split_re`.
        SplitName(String),
    }

    /// Split names in reference order with the data files of each split.
    pub(super) type Splits = Vec<(String, Vec<String>)>;

    /// `get_data_patterns` followed by `DataFilesDict.from_patterns` with
    /// `allowed_extensions`, for repository-relative file paths.
    ///
    /// Splits whose files are all filtered out by extension stay in the
    /// result with no files, as in `DataFilesList.from_patterns`.
    pub(super) fn resolve(paths: &[&str], allowed: &[&str]) -> Result<Splits, Failure> {
        Ok(data_files_patterns(paths)?
            .into_iter()
            .map(|(split, patterns)| {
                let files = patterns
                    .iter()
                    .flat_map(|pattern| resolve_pattern(pattern, paths, Some(allowed)))
                    .collect();
                (split, files)
            })
            .collect())
    }

    /// `_get_data_files_patterns`: the first tier that matches any file wins.
    fn data_files_patterns(paths: &[&str]) -> Result<Vec<(String, Vec<String>)>, Failure> {
        let sharded = resolve_pattern(&SPLIT_PATTERN_SHARDED.replace("{split}", "*"), paths, None);
        if !sharded.is_empty() {
            return sharded_splits(&sharded);
        }
        for tier in default_patterns() {
            let splits: Vec<_> = tier
                .into_iter()
                .filter(|(_, patterns)| {
                    patterns
                        .iter()
                        .any(|pattern| !resolve_pattern(pattern, paths, None).is_empty())
                })
                .collect();
            if !splits.is_empty() {
                return Ok(splits);
            }
        }
        Err(Failure::Empty)
    }

    fn sharded_splits(files: &[String]) -> Result<Vec<(String, Vec<String>)>, Failure> {
        let base = SPLIT_PATTERN_SHARDED.rsplit('/').next().unwrap_or_default();
        let name = string_to_dict_regex(base);
        let valid = Regex::new(r"^\w+(\.\w+)*$").unwrap();
        let mut splits = std::collections::BTreeSet::new();
        for file in files {
            let basename = file.rsplit('/').next().unwrap_or_default();
            let split = &name.captures(basename).unwrap()[1];
            splits.insert(split.to_owned());
        }
        if let Some(bad) = splits.iter().find(|s| !valid.is_match(s)) {
            return Err(Failure::SplitName(bad.clone()));
        }
        let defaults = DEFAULT_SPLITS
            .iter()
            .filter(|s| splits.contains(**s))
            .map(|s| s.to_string());
        let others = splits
            .iter()
            .filter(|s| !DEFAULT_SPLITS.contains(&s.as_str()))
            .cloned();
        Ok(defaults
            .chain(others)
            .map(|split| {
                let pattern = SPLIT_PATTERN_SHARDED.replace("{split}", &split);
                (split, vec![pattern])
            })
            .collect())
    }

    /// `string_to_dict`'s regex for a pattern with one `{split}` field. Python
    /// uses `re.search`, which for a leading greedy `.+` matches from the start.
    fn string_to_dict_regex(pattern: &str) -> Regex {
        let (before, after) = pattern.split_once("{split}").unwrap();
        Regex::new(&format!("{before}(.+){after}")).unwrap()
    }

    /// `ALL_DEFAULT_PATTERNS` in order, each split with its patterns.
    fn default_patterns() -> Vec<Vec<(String, Vec<String>)>> {
        let keywords = |bases: &[&str]| {
            SPLIT_KEYWORDS
                .iter()
                .map(|(split, words)| {
                    let patterns = words
                        .iter()
                        .flat_map(|word| {
                            bases.iter().map(move |base| {
                                base.replace("{keyword}", word)
                                    .replace("{sep}", NON_WORDS_CHARS)
                            })
                        })
                        .collect();
                    (split.to_string(), patterns)
                })
                .collect()
        };
        let one = |split: &str, patterns: &[&str]| {
            vec![(
                split.to_owned(),
                patterns.iter().map(|p| p.to_string()).collect(),
            )]
        };
        vec![
            one("logs", &["**/*.eval"]),
            one("test", &["**/task.toml", "**/instruction.md"]),
            keywords(&KEYWORDS_IN_DIR_NAME_BASE_PATTERNS),
            keywords(&KEYWORDS_IN_FILENAME_BASE_PATTERNS),
            one("train", &["**"]),
        ]
    }

    /// `_ALL_ALLOWED_EXTENSIONS` as `packaged_modules/__init__.py` builds it:
    /// every `_EXTENSION_TO_MODULE` key, folder extensions also in upper case.
    /// The extension names come from production; the case rule is ported.
    pub(super) fn all_allowed_extensions() -> Vec<String> {
        let mut out: Vec<_> = super::BUILDER_EXTENSIONS
            .iter()
            .map(|ext| format!(".{ext}"))
            .collect();
        for ext in super::FOLDER_EXTENSIONS {
            out.push(format!(".{ext}"));
            out.push(format!(".{}", ext.to_uppercase()));
        }
        out
    }

    /// `DataFilesPatternsDict.resolve` for a card configuration's sanitized
    /// `data_files`, or `None` for the `FileNotFoundError` that a literal
    /// path raises when it resolves to no file.
    pub(super) fn resolve_config(
        splits: &[(&str, &[&str])],
        paths: &[&str],
        allowed: &[String],
    ) -> Option<Splits> {
        let allowed: Vec<&str> = allowed.iter().map(String::as_str).collect();
        splits
            .iter()
            .map(|(split, patterns)| {
                let mut files = Vec::new();
                for pattern in *patterns {
                    let found = resolve_pattern(pattern, paths, Some(&allowed));
                    if found.is_empty() && !pattern.contains(['*', '?', '[']) {
                        return None;
                    }
                    files.extend(found);
                }
                Some((split.to_string(), files))
            })
            .collect()
    }

    /// `resolve_pattern` over repository-relative file paths. fsspec returns
    /// glob matches in sorted order. An empty result stands for the
    /// `FileNotFoundError` that callers of glob patterns ignore.
    pub(super) fn resolve_pattern(
        pattern: &str,
        paths: &[&str],
        allowed: Option<&[&str]>,
    ) -> Vec<String> {
        let glob = glob_translate(pattern);
        let pattern_base = basename(pattern);
        let mut out: Vec<String> = paths
            .iter()
            .filter(|path| glob.is_match(path))
            .filter(|path| {
                let name = basename(path);
                !FILES_TO_IGNORE.contains(&name) || name == pattern_base
            })
            .filter(|path| !inside_unrequested_special_dir(path, pattern))
            .filter(|path| !unrequested_hidden(path, pattern))
            .filter(|path| {
                allowed.is_none_or(|allowed| {
                    basename(path)
                        .split('.')
                        .skip(1)
                        .any(|suffix| allowed.contains(&format!(".{suffix}").as_str()))
                })
            })
            .map(|path| path.to_string())
            .collect();
        out.sort();
        out
    }

    fn basename(path: &str) -> &str {
        path.rsplit('/').next().unwrap_or(path)
    }

    fn parent_parts(path: &str) -> Vec<&str> {
        let mut parts: Vec<_> = path.split('/').collect();
        parts.pop();
        parts
    }

    fn inside_unrequested_special_dir(path: &str, pattern: &str) -> bool {
        let count = |p: &str| {
            parent_parts(p)
                .into_iter()
                .filter(|part| part.starts_with("__"))
                .count()
        };
        count(path) != count(pattern)
    }

    fn unrequested_hidden(path: &str, pattern: &str) -> bool {
        let count = |p: &str| {
            p.split('/')
                .filter(|part| part.starts_with('.') && !part.bytes().all(|b| b == b'.'))
                .count()
        };
        count(path) != count(pattern)
    }

    /// fsspec 2023.12+ `glob_translate`, anchored like `re.match(... \Z)`.
    fn glob_translate(pattern: &str) -> Regex {
        let parts: Vec<_> = pattern.split('/').collect();
        let last = parts.len() - 1;
        let mut out = String::from("^(?s:");
        for (idx, part) in parts.iter().enumerate() {
            match *part {
                "*" if idx < last => out.push_str("[^/]+/"),
                "*" => out.push_str("[^/]+"),
                "**" if idx < last => out.push_str("(?:.+/)?"),
                "**" => out.push_str(".*"),
                part => {
                    out.push_str(&translate_part(part));
                    if idx < last {
                        out.push('/');
                    }
                }
            }
        }
        out.push_str(")$");
        Regex::new(&out).unwrap()
    }

    /// `fnmatch._translate` for one path component, with `*` and `?` bound to
    /// that component.
    fn translate_part(part: &str) -> String {
        let chars: Vec<char> = part.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '*' => {
                    out.push_str("[^/]*");
                    while chars.get(i + 1) == Some(&'*') {
                        i += 1;
                    }
                }
                '?' => out.push_str("[^/]"),
                '[' => match class(&chars[i + 1..]) {
                    Some((class, used)) => {
                        out.push_str(&class);
                        i += used;
                    }
                    None => out.push_str(r"\["),
                },
                c => out.push_str(&regex::escape(&c.to_string())),
            }
            i += 1;
        }
        out
    }

    /// Translates the body after `[`, returning the class and the characters
    /// consumed including `]`, or `None` when the class never closes.
    fn class(chars: &[char]) -> Option<(String, usize)> {
        let mut i = 0;
        let negate = matches!(chars.first(), Some('!'));
        if negate {
            i += 1;
        }
        // A leading `]` is literal in fnmatch.
        let start = i;
        while chars.get(i) != Some(&']') || i == start {
            chars.get(i)?;
            i += 1;
        }
        let body = &chars[start..i];
        let mut out = String::from(if negate { "[^" } else { "[" });
        let mut j = 0;
        while j < body.len() {
            let escape = |c: char| regex::escape(&c.to_string());
            if j + 2 < body.len() && body[j + 1] == '-' {
                if body[j] <= body[j + 2] {
                    out.push_str(&format!("{}-{}", escape(body[j]), escape(body[j + 2])));
                }
                j += 3;
            } else {
                out.push_str(&escape(body[j]));
                j += 1;
            }
        }
        if out.len() <= 2 {
            // fnmatch turns an empty class into "never" or, negated, "any".
            // `regex` has no `(?!)`, so spell "never" as an empty class.
            let empty = if negate { "." } else { r"[^\s\S]" };
            return Some((empty.to_owned(), i + 1));
        }
        out.push(']');
        Some((out, i + 1))
    }
}

#[test]
fn reference_model_follows_default_pattern_tiers() {
    use reference::{ALLOWED_EXTENSIONS, Failure, resolve};
    let split = |name: &str, files: &[&str]| {
        (
            name.to_owned(),
            files.iter().map(|f| f.to_string()).collect::<Vec<_>>(),
        )
    };
    let cases: [(&str, &[&str], Result<reference::Splits, Failure>); 7] = [
        (
            "sharded names win and order defaults first",
            &[
                "data/zeta-00000-of-00001.parquet",
                "data/test-00000-of-00001.parquet",
                "data/train-00000-of-00002.parquet",
                "data/train-00001-of-00002.parquet",
                "train.csv",
            ],
            Ok(vec![
                split(
                    "train",
                    &[
                        "data/train-00000-of-00002.parquet",
                        "data/train-00001-of-00002.parquet",
                    ],
                ),
                split("test", &["data/test-00000-of-00001.parquet"]),
                split("zeta", &["data/zeta-00000-of-00001.parquet"]),
            ]),
        ),
        (
            "directory keywords beat file keywords",
            &["data/train/a.csv", "data/dev/b.csv", "test.csv"],
            Ok(vec![
                split("train", &["data/train/a.csv"]),
                split("validation", &["data/dev/b.csv"]),
            ]),
        ),
        (
            "file keywords split on non-word characters",
            &["train_0.csv", "my-test.csv", "contest.csv", "README.md"],
            Ok(vec![
                split("train", &["train_0.csv"]),
                split("test", &["my-test.csv"]),
            ]),
        ),
        (
            "fallback takes every allowed file into train",
            &["a.csv", "b/c.jsonl", "notes.xml", "README.md"],
            Ok(vec![split("train", &["a.csv", "b/c.jsonl"])]),
        ),
        (
            "hidden and special directories never match",
            &[".hidden/a.csv", "__pycache__/b.csv", "c/.d.csv", "e.csv"],
            Ok(vec![split("train", &["e.csv"])]),
        ),
        (
            "ignored files alone are an empty dataset",
            &["README.md", "dataset_info.json", ".gitattributes"],
            Err(Failure::Empty),
        ),
        (
            "sharded split names must match the split regex",
            &["data/a-b-00000-of-00001.parquet"],
            Err(Failure::SplitName("a-b".into())),
        ),
    ];
    for (name, paths, expected) in cases {
        assert_eq!(resolve(paths, &ALLOWED_EXTENSIONS), expected, "{name}");
    }
}

/// Inferred splits from `Plan::resolve`, or `None` when it rejects the tree.
fn inferred_splits(dir: &str, paths: &[&str]) -> Option<reference::Splits> {
    let plan = Plan {
        name: "default".into(),
        dir: dir.into(),
        mappings: Vec::new(),
        options: Default::default(),
    };
    // `resolve` sorts the listing before planning.
    let mut paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
    paths.sort();
    Some(listed(plan.resolve(&paths, false).ok()?))
}

fn listed(config: Configuration) -> reference::Splits {
    let splits = config.splits.into_iter().map(|split| {
        let Source::Inline(inline) = split.source else {
            panic!("expected inline files")
        };
        (split.name, inline.files)
    });
    splits.collect()
}

/// The reference result relative to `dir`, or `None` when `load_dataset`
/// fails: no match, an invalid split name, or a split without allowed files.
fn reference_splits(dir: &str, paths: &[&str]) -> Option<reference::Splits> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let locals: Vec<&str> = paths
        .iter()
        .filter_map(|p| p.strip_prefix(&prefix))
        .collect();
    let splits = reference::resolve(&locals, &reference::ALLOWED_EXTENSIONS).ok()?;
    if splits.iter().any(|(_, files)| files.is_empty()) {
        return None;
    }
    let full = |file: String| format!("{prefix}{file}");
    Some(
        splits
            .into_iter()
            .map(|(name, files)| (name, files.into_iter().map(full).collect()))
            .collect(),
    )
}

#[test]
fn inferred_resolution_matches_the_reference_tiers() {
    let cases: [(&str, &str, &[&str]); 29] = [
        (
            "ignored names do not join the fallback split",
            "",
            &["config.json", "dataset_info.json", "a.csv"],
        ),
        ("only ignored names", "", &["README.md", "config.json"]),
        (
            "ignored names inside a split directory",
            "",
            &["train/config.json", "train/a.parquet"],
        ),
        (
            "hidden parts and special parents are dropped",
            "",
            &[
                ".hidden/a.parquet",
                "__pycache__/b.parquet",
                "c/.d.parquet",
                "__e.parquet",
                "f.parquet",
            ],
        ),
        (
            "hidden keyword directory selects no tier",
            "",
            &[".train/a.parquet", "b.parquet"],
        ),
        (
            "special directory inside a split directory",
            "",
            &["train/__x/a.parquet", "test/b.parquet"],
        ),
        (
            "hidden sharded file selects no tier",
            "",
            &["data/.train-00000-of-00001.parquet", "x.parquet"],
        ),
        (
            "hidden data_dir is the base",
            ".hidden",
            &[".hidden/a.parquet", ".hidden/.b.parquet"],
        ),
        (
            "sharded names with suffixes",
            "",
            &[
                "data/train-00000-of-00002-a1.parquet",
                "data/train-00001-of-00002-a1.parquet",
                "data/test-00000-of-00001.parquet",
                "train/x.parquet",
            ],
        ),
        (
            "sharded dotted custom split",
            "",
            &["data/my.split-00000-of-00001.parquet", "test.csv"],
        ),
        (
            "sharded invalid split name",
            "",
            &["data/a-b-00000-of-00001.parquet"],
        ),
        (
            "sharded tier without supported files",
            "",
            &["data/train-00000-of-00001.xml", "x.csv"],
        ),
        (
            "directory keyword forms",
            "",
            &[
                "my-train/a.parquet",
                "train_1/b.parquet",
                "x/eval.v2/c.parquet",
                "dev/d.csv",
                "test.parquet",
            ],
        ),
        (
            "one file in two directory splits",
            "",
            &["train/test/a.parquet"],
        ),
        (
            "one file twice in a split",
            "",
            &["train-x/train/a.parquet"],
        ),
        (
            "validation keyword order",
            "",
            &["val/a.parquet", "dev/b.parquet"],
        ),
        (
            "directory keywords need separators",
            "",
            &["xtrain/a.parquet", "trains/b.parquet"],
        ),
        (
            "file keyword forms",
            "",
            &["train_0.parquet", "my-test.csv", "contest.csv", "Train.csv"],
        ),
        (
            "file keyword needs a trailing separator",
            "",
            &["data-train", "train.parquet", "xtrain.parquet"],
        ),
        (
            "keywords are case-sensitive",
            "",
            &["TRAIN/a.parquet", "Test.parquet"],
        ),
        ("fallback takes every format", "", &["a.csv"]),
        (
            "fallback takes nested files",
            "",
            &["a.parquet", "b/c.parquet", "notes.txt"],
        ),
        ("extensions are case-sensitive", "", &["A.CSV"]),
        (
            "logs tier wins with no supported files",
            "",
            &["run.eval", "train.csv"],
        ),
        (
            "task tier wins with no supported files",
            "",
            &["task.toml", "data.parquet"],
        ),
        (
            "unsupported directory file selects its tier",
            "",
            &["train/notes.xml", "data.csv"],
        ),
        (
            "a split without supported files fails",
            "",
            &["train/a.csv", "test/b.xml"],
        ),
        (
            "data_dir scopes the tiers",
            "sub",
            &["sub/train/a.parquet", "other/test/b.parquet"],
        ),
        (
            "data_dir sharded files",
            "sub",
            &[
                "sub/data/test-00000-of-00001.csv",
                "data/train-00000-of-00001.csv",
            ],
        ),
    ];
    for (name, dir, paths) in cases {
        assert_eq!(
            inferred_splits(dir, paths),
            reference_splits(dir, paths),
            "{name}"
        );
    }
}

/// A README card with one configuration over `data_dir` and `data_files`.
fn card(dir: &str, splits: &[(&str, &[&str])]) -> String {
    let mut yaml = String::from("---\nconfigs:\n- config_name: default\n");
    if !dir.is_empty() {
        yaml += &format!("  data_dir: '{dir}'\n");
    }
    yaml += "  data_files:\n";
    for (split, patterns) in splits {
        yaml += &format!("  - split: {split}\n    path:\n");
        for pattern in *patterns {
            yaml += &format!("    - '{pattern}'\n");
        }
    }
    yaml + "---\n"
}

/// Splits of a one-configuration card from `Plan::resolve`, or `None` when
/// it rejects the tree.
fn explicit_splits(
    dir: &str,
    splits: &[(&str, &[&str])],
    paths: &[&str],
) -> Option<reference::Splits> {
    let config = configs(&card(dir, splits)).ok()??.remove(0);
    let mut paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
    paths.sort();
    Some(listed(Plan::new(config).ok()?.resolve(&paths, true).ok()?))
}

/// `DataFilesPatternsDict.resolve` under `data_dir`, or `None` when
/// `load_dataset` fails or a split has no file for Crab to list.
fn reference_explicit(
    dir: &str,
    splits: &[(&str, &[&str])],
    paths: &[&str],
) -> Option<reference::Splits> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let locals: Vec<&str> = paths
        .iter()
        .filter_map(|p| p.strip_prefix(&prefix))
        .collect();
    let allowed = reference::all_allowed_extensions();
    let splits = reference::resolve_config(splits, &locals, &allowed)?;
    if splits.iter().any(|(_, files)| files.is_empty()) {
        return None;
    }
    let full = |file: String| format!("{prefix}{file}");
    Some(
        splits
            .into_iter()
            .map(|(name, files)| (name, files.into_iter().map(full).collect()))
            .collect(),
    )
}

#[test]
fn explicit_patterns_match_the_reference_ignore_rules() {
    let cases: [(&str, &str, &str, &[&str]); 10] = [
        (
            "a recursive glob drops ignored, hidden and special paths",
            "",
            "**",
            &[
                ".hidden/a.parquet",
                "__x/b.parquet",
                "c.parquet",
                "README.md",
                "config.json",
                ".gitattributes",
            ],
        ),
        (
            "a pattern naming an ignored file keeps it",
            "",
            "config.json",
            &["config.json"],
        ),
        (
            "a glob over only ignored names matches nothing",
            "",
            "*.json",
            &["dataset_info.json", "dataset_dict.json"],
        ),
        (
            "a spelled-out hidden directory is kept",
            "",
            ".hidden/*.csv",
            &[".hidden/a.csv"],
        ),
        (
            "a hidden file needs its own hidden part",
            "",
            ".hidden/*",
            &[".hidden/.b.csv"],
        ),
        (
            "a hidden wildcard part requests hidden files",
            "",
            ".*/.*",
            &[".hidden/.b.csv"],
        ),
        (
            "a spelled-out special directory is kept",
            "",
            "__*/*.csv",
            &["__x/a.csv"],
        ),
        (
            "a wildcard directory does not request a special one",
            "",
            "*/a.csv",
            &["__x/a.csv"],
        ),
        (
            "a special file name is not a special directory",
            "",
            "*.csv",
            &["__x.csv"],
        ),
        (
            "a hidden data_dir is the base",
            ".hidden",
            "*.csv",
            &[".hidden/a.csv", ".hidden/.b.csv"],
        ),
    ];
    for (name, dir, pattern, paths) in cases {
        let splits: &[(&str, &[&str])] = &[("train", &[pattern])];
        assert_eq!(
            explicit_splits(dir, splits, paths),
            reference_explicit(dir, splits, paths),
            "{name}"
        );
    }
}

#[test]
fn explicit_globs_match_the_reference_fnmatch_rules() {
    let cases: [(&str, &str, &[&str]); 15] = [
        (
            "`**` inside a name stays in one component",
            "**.csv",
            &["a.csv", "b/c.csv"],
        ),
        (
            "`**/` matches zero or more directories",
            "data/**/x.csv",
            &["data/x.csv", "data/a/x.csv", "data/a/b/x.csv"],
        ),
        (
            "`**` after a prefix acts as `*`",
            "a**/b.csv",
            &["a/b.csv", "ab/b.csv", "a/c/b.csv"],
        ),
        (
            "a keyword directory under any parent",
            "**/train/*",
            &["train/a.csv", "foo/train/b.csv", "foo/train/c/d.csv"],
        ),
        ("`*` needs one component", "*/*.csv", &["a.csv", "b/c.csv"]),
        ("`?` matches one character", "?.csv", &["a.csv", "ab.csv"]),
        (
            "`^` is a class member",
            "[^a]*.csv",
            &["^x.csv", "a.csv", "b.csv"],
        ),
        ("`!` negates a class", "[!a]*.csv", &["a.csv", "b.csv"]),
        (
            "a leading `]` is a member",
            "[]a]*.csv",
            &["]x.csv", "a.csv", "b.csv"],
        ),
        ("an unclosed `[` is literal", "[a.csv", &["[a.csv", "a.csv"]),
        (
            "`[` is a class member",
            "[[a].csv",
            &["[.csv", "a.csv", "b.csv"],
        ),
        (
            "a class never spans components",
            "data/[a/b].csv",
            &["data/[a/b].csv", "data/a.csv"],
        ),
        (
            "a reversed range matches nothing",
            "[z-a].csv",
            &["a.csv", "z.csv"],
        ),
        (
            "a negated empty class matches one character",
            "[!z-a].csv",
            &["a.csv", "bb.csv"],
        ),
        (
            "`-` and `^` after `!` are members",
            "[!-^]*.csv",
            &["-.csv", "^.csv", "a.csv"],
        ),
    ];
    for (name, pattern, paths) in cases {
        let splits: &[(&str, &[&str])] = &[("train", &[pattern])];
        assert_eq!(
            explicit_splits("", splits, paths),
            reference_explicit("", splits, paths),
            "{name}"
        );
    }
}

#[test]
fn explicit_splits_match_the_reference_files_and_order() {
    type Case<'a> = (
        &'a str,
        &'a str,
        &'a [(&'a str, &'a [&'a str])],
        &'a [&'a str],
    );
    let cases: [Case; 7] = [
        (
            "files without a loadable extension are dropped",
            "",
            &[("train", &["*"])],
            &["a.csv", "notes.py", "c.csv"],
        ),
        (
            "a literal path without a loadable extension fails",
            "",
            &[("train", &["notes.py"])],
            &["notes.py"],
        ),
        (
            "a missing literal path fails",
            "",
            &[("train", &["missing.csv"])],
            &["a.csv"],
        ),
        (
            "an unmatched glob adds nothing beside other patterns",
            "",
            &[("train", &["missing-*.csv", "a.csv"])],
            &["a.csv"],
        ),
        (
            "patterns concatenate in declared order",
            "",
            &[("train", &["b.csv", "a*.csv"])],
            &["a1.csv", "a0.csv", "b.csv"],
        ),
        (
            "splits keep their declared order",
            "",
            &[
                ("test", &["t.csv"]),
                ("custom", &["c.csv"]),
                ("train", &["a.csv"]),
            ],
            &["a.csv", "c.csv", "t.csv"],
        ),
        (
            "data_dir prefixes every pattern",
            "rows",
            &[("validation", &["**/*.jsonl"]), ("train", &["*.jsonl"])],
            &["rows/a.jsonl", "rows/x/b.jsonl", "a.jsonl"],
        ),
    ];
    for (name, dir, splits, paths) in cases {
        assert_eq!(
            explicit_splits(dir, splits, paths),
            reference_explicit(dir, splits, paths),
            "{name}"
        );
    }
}

#[test]
fn loadable_extensions_follow_the_reference_case_rules() {
    let allowed = reference::all_allowed_extensions();
    let allowed: Vec<&str> = allowed.iter().map(String::as_str).collect();
    let names = [
        "a.csv",
        "a.CSV",
        "a.Csv",
        "a.PNG",
        "a.png",
        "a.Png",
        "a.PDB",
        "a.MD",
        "a.md",
        "a.tar.gz",
        "a.gz",
        "a",
        "a.manifest",
    ];
    let reference: Vec<bool> = names
        .iter()
        .map(|name| !reference::resolve_pattern(name, &[name], Some(&allowed)).is_empty())
        .collect();
    assert_eq!(names.map(loadable).to_vec(), reference);
}

#[test]
fn default_configuration_is_listed_first_and_unique() {
    let config = |name: &str, default: bool| Config {
        config_name: name.into(),
        default,
        data_dir: None,
        data_files: None,
        options: Default::default(),
    };
    let order = |configs: Vec<Config>| {
        default_first(configs).ok().map(|configs| {
            configs
                .into_iter()
                .map(|c| c.config_name)
                .collect::<Vec<_>>()
        })
    };
    let cases = [
        (
            vec![config("a", false), config("b", true)],
            Some(vec!["b", "a"]),
        ),
        (
            vec![config("a", false), config("default", false)],
            Some(vec!["default", "a"]),
        ),
        (
            vec![config("a", false), config("b", false)],
            Some(vec!["a", "b"]),
        ),
        (vec![config("default", false), config("b", true)], None),
        (vec![config("a", true), config("b", true)], None),
    ];
    for (configs, expected) in cases {
        let expected = expected.map(|names| names.into_iter().map(String::from).collect());
        assert_eq!(order(configs), expected);
    }
}

#[test]
fn inferred_listing_opens_every_tree_until_sharded_files_decide() {
    let plan = |dir: &str| Plan {
        name: "default".into(),
        dir: dir.into(),
        mappings: Vec::new(),
        options: Default::default(),
    };
    let sharded = ["data/train-00000-of-00001.parquet".to_owned()];
    let visits = [
        plan("").visit("foo", &[]),
        plan("").visit("foo/bar", &[]),
        plan("").visit("foo", &sharded),
        plan("sub").visit("sub/foo", &sharded),
        plan("sub").visit("other", &[]),
        plan("sub/x").visit("sub", &[]),
    ];
    assert_eq!(visits, [true, true, false, true, false, true]);
}

#[test]
fn listing_opens_hidden_and_special_trees_only_when_requested() {
    let inferred = Plan {
        name: "default".into(),
        dir: String::new(),
        mappings: Vec::new(),
        options: Default::default(),
    };
    let explicit = |pattern: &str| Plan {
        name: "default".into(),
        dir: String::new(),
        mappings: vec![("train".into(), vec![pattern.into()])],
        options: Default::default(),
    };
    let visits = [
        inferred.visit(".train", &[]),
        inferred.visit("train/__x", &[]),
        explicit("**").visit(".github", &[]),
        explicit(".hidden/*.csv").visit(".hidden", &[]),
        explicit("__*/*.csv").visit("__x", &[]),
    ];
    assert_eq!(visits, [false, false, false, true, true]);
}

#[test]
fn card_configs_keep_builder_option_keys() {
    let yaml = "---\nconfigs:\n- config_name: tuned\n  default: true\n  data_dir: rows\n  data_files: train.csv\n  sep: ';'\n  num_proc: 4\n---";
    let config = configs(yaml).unwrap().unwrap().remove(0);
    let keys: Vec<_> = config.options.keys().filter_map(|k| k.as_str()).collect();
    assert_eq!(keys, ["sep", "num_proc"]);
}

#[test]
fn manifests_without_options_parse_unchanged() {
    let manifest = Manifest::parse(
        r#"{"version":1,"configurations":[{"name":"default","splits":[{"name":"train","files":["a.csv"]}]}]}"#,
    )
    .unwrap();
    assert!(manifest.splits().all(|s| s.viewer && s.options().is_ok()));
}

#[test]
fn unsupported_manifest_options_keep_the_split_listed_and_name_the_key() {
    let manifest = Manifest::parse(
        r#"{"version":1,"configurations":[{"name":"default","options":{"sep":";","num_proc":4},
            "splits":[{"name":"train","files":["a.csv"]}]}]}"#,
    )
    .unwrap();
    let split = manifest.splits().next().unwrap();
    let Err(error) = split.options() else {
        panic!("expected unsupported options")
    };
    assert!(
        !split.viewer
            && matches!(error, Problem::Builder(_))
            && error.to_string().contains("`num_proc`")
    );
}

#[test]
fn mixed_and_unsupported_splits_stay_listed_without_the_viewer() {
    let yaml = card(
        "",
        &[
            ("train", &["a.csv", "b.jsonl"]),
            ("test", &["c.xml"]),
            ("validation", &["d.txt.gz", "e.txt.gz"]),
        ],
    );
    let config = configs(&yaml).unwrap().unwrap().remove(0);
    let paths = ["a.csv", "b.jsonl", "c.xml", "d.txt.gz", "e.txt.gz"].map(String::from);
    let manifest = Manifest {
        readme: None,
        version: 1,
        card: None,
        configurations: vec![Plan::new(config).unwrap().resolve(&paths, true).unwrap()],
        definition: Definition::Readme,
    }
    .validate()
    .unwrap();
    let listed: Vec<_> = manifest.splits().map(|s| (s.split, s.viewer)).collect();
    assert_eq!(
        listed,
        [("train", false), ("test", false), ("validation", true)]
    );
}

#[test]
fn inferred_layouts_keep_text_and_arrow_files() {
    let splits = inferred_splits("", &["train/a.txt.gz", "test/b.arrow", "notes.xml"]);
    assert_eq!(
        splits,
        Some(vec![
            ("train".to_owned(), vec!["train/a.txt.gz".to_owned()]),
            ("test".to_owned(), vec!["test/b.arrow".to_owned()]),
        ])
    );
}

#[test]
fn overlapping_hub_patterns_survive_manifest_validation_in_order() {
    let yaml = card("", &[("train", &["*.csv", "a.csv"])]);
    let config = configs(&yaml).unwrap().unwrap().remove(0);
    let paths = ["a.csv", "b.csv"].map(String::from);
    let manifest = Manifest {
        readme: None,
        version: 1,
        card: None,
        configurations: vec![Plan::new(config).unwrap().resolve(&paths, true).unwrap()],
        definition: Definition::Readme,
    }
    .validate()
    .unwrap();
    assert_eq!(
        manifest.splits().next().unwrap().files,
        ["a.csv", "b.csv", "a.csv"]
    );
}
