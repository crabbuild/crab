//! Namespace and table names, and the prefix that binds a catalog to one
//! repository and one ref.
//!
//! Names follow S3 Tables' namespace rules, so every name is a valid path
//! component that cannot collide with a namespace marker.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use uuid::Uuid;

use super::error::CatalogError;

/// Longest name, so that `<name>.json` fits common 255-byte file name limits.
const MAX_NAME_BYTES: usize = 250;
/// Deepest namespace nesting; each level is a folder in the Git tree.
const MAX_NAMESPACE_DEPTH: usize = 16;
/// The separator between namespace levels in an Iceberg REST path.
const NAMESPACE_SEPARATOR: char = '\u{1f}';
/// Device names that Windows reserves. A file or folder named after one
/// breaks checkouts there, with or without an extension.
const WINDOWS_DEVICES: [&str; 24] = [
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

fn valid(name: &str) -> bool {
    let bytes = name.as_bytes();
    let edge = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    !bytes.is_empty()
        && bytes.len() <= MAX_NAME_BYTES
        && bytes.first().is_some_and(edge)
        && bytes.last().is_some_and(edge)
        && bytes.iter().all(|byte| edge(byte) || *byte == b'_')
        && !WINDOWS_DEVICES.contains(&name)
}

fn invalid(kind: &str, name: &str) -> CatalogError {
    CatalogError::BadRequest(format!(
        "Invalid {kind} name {name:?}: use 1 to {MAX_NAME_BYTES} lowercase letters, digits, \
         and underscores, starting and ending with a letter or digit"
    ))
}

/// A namespace of one or more valid levels.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Namespace(Vec<String>);

impl Namespace {
    pub(super) fn new(levels: Vec<String>) -> Result<Self, CatalogError> {
        if levels.is_empty() || levels.len() > MAX_NAMESPACE_DEPTH {
            return Err(CatalogError::BadRequest(format!(
                "A namespace has 1 to {MAX_NAMESPACE_DEPTH} levels"
            )));
        }
        if let Some(level) = levels.iter().find(|level| !valid(level)) {
            return Err(invalid("namespace", level));
        }
        Ok(Self(levels))
    }

    /// Parses a namespace path parameter, whose levels the REST
    /// specification separates with the unit separator.
    pub(super) fn from_path(parameter: &str) -> Result<Self, CatalogError> {
        Self::new(
            parameter
                .split(NAMESPACE_SEPARATOR)
                .map(str::to_owned)
                .collect(),
        )
    }

    pub(super) fn levels(&self) -> &[String] {
        &self.0
    }

    pub(super) fn parent(&self) -> Option<Self> {
        let (_, parent) = self.0.split_last()?;
        (!parent.is_empty()).then(|| Self(parent.to_vec()))
    }

    pub(super) fn child(&self, level: &str) -> Option<Self> {
        let mut levels = self.0.clone();
        levels.push(level.to_owned());
        Self::new(levels).ok()
    }

    /// The single-level namespace `level`, when it is a valid name.
    pub(super) fn top(level: &str) -> Option<Self> {
        Self::new(vec![level.to_owned()]).ok()
    }
}

impl std::fmt::Display for Namespace {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0.join("."))
    }
}

/// A table: its namespace and name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct TableName {
    pub(super) namespace: Namespace,
    pub(super) name: String,
}

impl TableName {
    pub(super) fn new(namespace: Namespace, name: &str) -> Result<Self, CatalogError> {
        if !valid(name) {
            return Err(invalid("table", name));
        }
        Ok(Self {
            namespace,
            name: name.to_owned(),
        })
    }
}

impl std::fmt::Display for TableName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}.{}", self.namespace, self.name)
    }
}

/// The catalog prefix for a repository and a full ref name. It uses only
/// letters, digits, `-`, `_`, and `.`, because clients differ in how they
/// encode a prefix into request paths.
pub(super) fn prefix(repository: Uuid, reference: &str) -> String {
    format!(
        "{}.{}",
        repository.simple(),
        URL_SAFE_NO_PAD.encode(reference)
    )
}

/// The repository and full ref name a prefix binds.
pub(super) fn parse_prefix(prefix: &str) -> Option<(Uuid, String)> {
    let (id, reference) = prefix.split_once('.')?;
    let repository = Uuid::try_parse(id).ok()?;
    if repository.simple().to_string() != id {
        return None;
    }
    let reference = String::from_utf8(URL_SAFE_NO_PAD.decode(reference).ok()?).ok()?;
    Some((repository, reference))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_namespace_rules() {
        for name in ["events", "a", "daily_rollup", "v2", "t1_b"] {
            assert!(valid(name), "{name}");
        }
        let long = "a".repeat(MAX_NAME_BYTES + 1);
        for name in [
            "", "_a", "a_", "Events", "a-b", "a.b", "a b", "con", "lpt1", &long,
        ] {
            assert!(!valid(name), "{name}");
        }
    }

    #[test]
    fn namespace_paths_split_on_the_unit_separator() {
        let namespace = Namespace::from_path("analytics\u{1f}daily").unwrap();
        assert_eq!(namespace.levels(), ["analytics", "daily"]);
        assert_eq!(namespace.to_string(), "analytics.daily");
        assert_eq!(namespace.parent(), Namespace::top("analytics"));
        assert!(Namespace::from_path("analytics\u{1f}").is_err());
    }

    #[test]
    fn prefixes_round_trip_refs_in_path_safe_characters() {
        let repository = Uuid::now_v7();
        for reference in ["refs/heads/main", "refs/heads/feature/ü", "refs/tags/v1.0"] {
            let prefix = prefix(repository, reference);
            assert!(
                prefix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)),
                "{prefix}"
            );
            assert_eq!(
                parse_prefix(&prefix),
                Some((repository, reference.to_owned()))
            );
        }
        let upper = prefix(repository, "refs/heads/main").to_ascii_uppercase();
        assert_eq!(parse_prefix(&upper), None);
    }
}
