//! The specification inside a `.gem` file, and the version rules RubyGems
//! applies to it.

use std::{cmp::Ordering, collections::BTreeMap, io::Read as _};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;

pub(super) const RUBY: &str = "ruby";

/// The largest specification accepted, decompressed. A specification lists
/// every file in its gem, so large gems carry large specifications.
const MAX_SPECIFICATION_BYTES: u64 = 8 * 1024 * 1024;

const OPERATORS: [&str; 7] = ["=", "!=", ">", "<", ">=", "<=", "~>"];

/// What resolvers read for one gem file. It is stored as the version's
/// metadata, so the registry-wide index read carries nothing else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Resolution {
    pub platform: String,
    pub dependencies: Vec<Dependency>,
    pub required_ruby_version: Requirement,
    pub required_rubygems_version: Requirement,
}

/// A `Gem::Requirement` as `(operator, version)` constraints, each checked at
/// publication so the indexes can join them unescaped.
pub(super) type Requirement = Vec<(String, String)>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Dependency {
    pub name: String,
    pub requirement: Requirement,
    pub development: bool,
}

/// The rest of the specification, stored with the gem file and read only to
/// rebuild the specification `gem install` loads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Details {
    pub rubygems_version: String,
    pub specification_version: u8,
    pub date: String,
    pub authors: Vec<String>,
    pub email: Vec<String>,
    pub licenses: Vec<String>,
    pub metadata: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Specification {
    pub name: String,
    pub version: String,
    pub summary: String,
    pub description: String,
    pub homepage: Option<String>,
    pub resolution: Resolution,
    pub details: Details,
}

impl Specification {
    /// Reads the specification from a gem's `metadata.gz`, the YAML that
    /// `gem build` writes.
    pub(super) fn from_gem(gem: &[u8]) -> Result<Self, &'static str> {
        const NOT_A_GEM: &str = "the upload is not a gem archive";
        let mut archive = tar::Archive::new(gem);
        for entry in archive.entries().map_err(|_| NOT_A_GEM)? {
            let entry = entry.map_err(|_| NOT_A_GEM)?;
            if entry.path_bytes().as_ref() != b"metadata.gz" {
                continue;
            }
            let mut yaml = Vec::new();
            GzDecoder::new(entry)
                .take(MAX_SPECIFICATION_BYTES + 1)
                .read_to_end(&mut yaml)
                .map_err(|_| "the gem's metadata.gz is not valid gzip")?;
            if yaml.len() as u64 > MAX_SPECIFICATION_BYTES {
                return Err("the gem specification is too large");
            }
            let yaml: Value = serde_yaml::from_slice(&yaml)
                .map_err(|_| "the gem specification is not valid YAML")?;
            return Self::from_yaml(&yaml);
        }
        Err("the gem has no metadata.gz")
    }

    fn from_yaml(spec: &Value) -> Result<Self, &'static str> {
        let name = text(spec, "name")
            .filter(|name| valid_name(name))
            .ok_or("the gem name is invalid")?;
        let version = field(spec, "version")
            .and_then(|version| text(version, "version"))
            .filter(|version| valid_version(version))
            .ok_or("the gem version is invalid")?;
        let platform = text(spec, "platform").unwrap_or(RUBY);
        if !valid_platform(platform) {
            return Err("the gem platform is invalid");
        }
        let dependencies = field(spec, "dependencies")
            .map(|dependencies| {
                dependencies
                    .as_sequence()
                    .ok_or("the gem dependencies are invalid")?
                    .iter()
                    .map(dependency)
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?
            .unwrap_or_default();
        let date = text(spec, "date")
            .and_then(|date| date.get(..10))
            .filter(|date| valid_date(date))
            .ok_or("the gem date is invalid")?;
        let specification_version = field(spec, "specification_version")
            .map_or(Some(4), |version| version.as_u64()?.try_into().ok())
            .ok_or("the gem specification version is invalid")?;
        let metadata = field(spec, "metadata")
            .map(|metadata| {
                metadata
                    .as_mapping()
                    .ok_or("the gem metadata is invalid")?
                    .iter()
                    .map(
                        |(key, value)| match (untag(key).as_str(), untag(value).as_str()) {
                            (Some(key), Some(value)) => Ok((key.to_owned(), value.to_owned())),
                            _ => Err("the gem metadata is invalid"),
                        },
                    )
                    .collect::<Result<BTreeMap<_, _>, _>>()
            })
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            name: name.to_owned(),
            version: version.to_owned(),
            summary: text(spec, "summary").unwrap_or_default().to_owned(),
            description: text(spec, "description").unwrap_or_default().to_owned(),
            homepage: text(spec, "homepage").map(ToOwned::to_owned),
            resolution: Resolution {
                platform: platform.to_owned(),
                dependencies,
                required_ruby_version: requirement(field(spec, "required_ruby_version"))?,
                required_rubygems_version: requirement(field(spec, "required_rubygems_version"))?,
            },
            details: Details {
                rubygems_version: text(spec, "rubygems_version")
                    .unwrap_or_default()
                    .to_owned(),
                specification_version,
                date: date.to_owned(),
                authors: texts(spec, "authors")?,
                email: texts(spec, "email")?,
                licenses: texts(spec, "licenses")?,
                metadata,
            },
        })
    }

    /// The registry version of this gem file: its version, followed by its
    /// platform unless it is pure Ruby.
    pub(super) fn version_key(&self) -> String {
        if self.resolution.platform == RUBY {
            self.version.clone()
        } else {
            format!("{}-{}", self.version, self.resolution.platform)
        }
    }
}

/// Splits a registry version into the gem version and platform. Gem versions
/// never contain `-`, so the first one ends the version.
pub(super) fn split_version_key(key: &str) -> (&str, &str) {
    key.split_once('-').unwrap_or((key, RUBY))
}

/// Gem names as `gem build` accepts them.
pub(super) fn valid_name(name: &str) -> bool {
    name.len() <= 200
        && name.bytes().any(|byte| byte.is_ascii_alphabetic())
        && valid_name_characters(name)
        && !name.starts_with(['.', '-', '_'])
}

/// Dependency names reach the compact index unchanged, so they may only hold
/// the characters gem names may.
fn valid_name_characters(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// Versions as RubyGems stores them: `gem build` rewrites any `-` as `.pre.`.
pub(super) fn valid_version(version: &str) -> bool {
    let mut segments = version.split('.');
    version.len() <= 128
        && segments
            .next()
            .is_some_and(|first| !first.is_empty() && first.bytes().all(|b| b.is_ascii_digit()))
        && segments.all(|segment| {
            !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

fn valid_platform(platform: &str) -> bool {
    !platform.is_empty()
        && platform.len() <= 64
        && platform
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        && !platform.starts_with('-')
        && !platform.ends_with('-')
}

fn valid_date(date: &str) -> bool {
    date.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    })
}

/// A gem version is a prerelease when it contains a letter.
pub(super) fn prerelease(version: &str) -> bool {
    version.bytes().any(|byte| byte.is_ascii_alphabetic())
}

#[derive(PartialEq, Eq)]
enum Segment<'a> {
    Number(&'a str),
    Letters(&'a str),
}

impl Ord for Segment<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Number(left), Self::Number(right)) => {
                left.len().cmp(&right.len()).then_with(|| left.cmp(right))
            }
            (Self::Letters(left), Self::Letters(right)) => left.cmp(right),
            (Self::Letters(_), Self::Number(_)) => Ordering::Less,
            (Self::Number(_), Self::Letters(_)) => Ordering::Greater,
        }
    }
}

impl PartialOrd for Segment<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Orders versions as `Gem::Version#<=>` does: digit runs numerically, letter
/// runs before any number, and trailing zeros ignored in both the release
/// part and the prerelease part.
pub(super) fn compare_versions(left: &str, right: &str) -> Ordering {
    let (left, right) = (canonical_segments(left), canonical_segments(right));
    let zero = Segment::Number("");
    (0..left.len().max(right.len()))
        .map(|index| {
            let left = left.get(index).unwrap_or(&zero);
            left.cmp(right.get(index).unwrap_or(&zero))
        })
        .find(|ordering| ordering.is_ne())
        .unwrap_or(Ordering::Equal)
}

fn canonical_segments(version: &str) -> Vec<Segment<'_>> {
    let bytes = version.as_bytes();
    let mut segments = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let digits = bytes[start].is_ascii_digit();
        if !digits && !bytes[start].is_ascii_alphabetic() {
            start += 1;
            continue;
        }
        let end = (start..bytes.len())
            .find(|&index| {
                bytes[index].is_ascii_digit() != digits || !bytes[index].is_ascii_alphanumeric()
            })
            .unwrap_or(bytes.len());
        let run = &version[start..end];
        segments.push(if digits {
            Segment::Number(run.trim_start_matches('0'))
        } else {
            Segment::Letters(run)
        });
        start = end;
    }
    let release = segments
        .iter()
        .position(|segment| matches!(segment, Segment::Letters(_)))
        .unwrap_or(segments.len());
    let mut prerelease = segments.split_off(release);
    for part in [&mut segments, &mut prerelease] {
        while part.last() == Some(&Segment::Number("")) {
            part.pop();
        }
    }
    segments.append(&mut prerelease);
    segments
}

fn untag(value: &Value) -> &Value {
    match value {
        Value::Tagged(tagged) => untag(&tagged.value),
        value => value,
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    untag(value)
        .get(key)
        .map(untag)
        .filter(|value| !value.is_null())
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    field(value, key)?.as_str()
}

/// A field that a gemspec may set to one string or a list of them.
fn texts(spec: &Value, key: &str) -> Result<Vec<String>, &'static str> {
    match field(spec, key) {
        None => Ok(Vec::new()),
        Some(Value::String(value)) => Ok(vec![value.clone()]),
        Some(Value::Sequence(values)) => values
            .iter()
            .map(|value| untag(value).as_str().map(ToOwned::to_owned))
            .collect::<Option<_>>()
            .ok_or("a gem specification list holds a non-string"),
        Some(_) => Err("a gem specification field has an unexpected type"),
    }
}

fn dependency(value: &Value) -> Result<Dependency, &'static str> {
    let name = text(value, "name")
        .filter(|name| valid_name_characters(name))
        .ok_or("a gem dependency name is invalid")?;
    let development = match text(value, "type") {
        None | Some(":runtime") => false,
        Some(":development") => true,
        Some(_) => return Err("a gem dependency type is invalid"),
    };
    Ok(Dependency {
        name: name.to_owned(),
        requirement: requirement(field(value, "requirement"))?,
        development,
    })
}

fn requirement(value: Option<&Value>) -> Result<Requirement, &'static str> {
    const INVALID: &str = "a gem requirement is invalid";
    let unconstrained = || vec![(">=".to_owned(), "0".to_owned())];
    let Some(value) = value else {
        return Ok(unconstrained());
    };
    let constraints = field(value, "requirements")
        .and_then(Value::as_sequence)
        .ok_or(INVALID)?
        .iter()
        .map(|constraint| {
            let [operator, version] = untag(constraint)
                .as_sequence()
                .map(Vec::as_slice)
                .ok_or(INVALID)?
            else {
                return Err(INVALID);
            };
            let operator = untag(operator)
                .as_str()
                .filter(|operator| OPERATORS.contains(operator))
                .ok_or(INVALID)?;
            let version = text(version, "version")
                .filter(|version| valid_version(version))
                .ok_or(INVALID)?;
            Ok((operator.to_owned(), version.to_owned()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(if constraints.is_empty() {
        unconstrained()
    } else {
        constraints
    })
}
