//! NuGet package ids, versions and the `.nuspec` manifest at the root of
//! every `.nupkg`.

use std::{
    cmp::Ordering,
    io::{Cursor, Read as _},
};

use quick_xml::{Reader, events::Event};
use serde::{Deserialize, Serialize};

/// nuget.org's limits, which `dotnet pack` output meets.
const MAX_ID_CHARS: usize = 100;
const MAX_VERSION_CHARS: usize = 64;
const MAX_DESCRIPTION_CHARS: usize = 4000;
const MAX_TITLE_CHARS: usize = 256;
/// Real manifests are a few KiB. The bound keeps one package from inflating
/// the version rows that every registration and search read returns.
const MAX_NUSPEC_BYTES: u64 = 256 * 1024;

/// Whether `id` is a NuGet package id: words of ASCII letters, digits and
/// `_`, joined by `.` or `-`.
pub(super) fn valid_id(id: &str) -> bool {
    id.len() <= MAX_ID_CHARS
        && id.split(['.', '-']).all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}

/// A NuGet version. `1.0` means `1.0.0`, a zero fourth part drops out,
/// release labels compare without case, and build metadata takes no part in
/// identity or order.
#[derive(Clone, Debug)]
pub(super) struct Version {
    numbers: [u32; 4],
    labels: Vec<String>,
    metadata: Option<String>,
}

impl Version {
    pub(super) fn parse(text: &str) -> Option<Self> {
        if text.len() > MAX_VERSION_CHARS {
            return None;
        }
        let (rest, metadata) = match text.split_once('+') {
            Some((rest, metadata)) => (rest, Some(metadata)),
            None => (text, None),
        };
        let (numbers, labels) = match rest.split_once('-') {
            Some((numbers, labels)) => (numbers, Some(labels)),
            None => (rest, None),
        };
        let parts: Vec<&str> = numbers.split('.').collect();
        if parts.len() > 4 {
            return None;
        }
        let mut values = [0; 4];
        for (value, part) in values.iter_mut().zip(&parts) {
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            *value = part
                .parse()
                .ok()
                .filter(|number| *number <= i32::MAX as u32)?;
        }
        if labels.is_some_and(|labels| !identifiers(labels))
            || metadata.is_some_and(|metadata| !identifiers(metadata))
        {
            return None;
        }
        Some(Self {
            numbers: values,
            labels: labels.map_or_else(Vec::new, |labels| {
                labels.split('.').map(str::to_owned).collect()
            }),
            metadata: metadata.map(str::to_owned),
        })
    }

    /// Three or four numeric parts and the release labels, without metadata.
    pub(super) fn normalized(&self) -> String {
        let [major, minor, patch, revision] = self.numbers;
        let mut text = format!("{major}.{minor}.{patch}");
        if revision != 0 {
            text.push_str(&format!(".{revision}"));
        }
        if !self.labels.is_empty() {
            text.push('-');
            text.push_str(&self.labels.join("."));
        }
        text
    }

    /// The normalized version and its build metadata, as registrations show
    /// it.
    pub(super) fn full(&self) -> String {
        match &self.metadata {
            Some(metadata) => format!("{}+{metadata}", self.normalized()),
            None => self.normalized(),
        }
    }

    /// The lowercase normalized version: NuGet's URL form and Crab's version
    /// key, so versions that differ only in label case or metadata collide.
    pub(super) fn key(&self) -> String {
        self.normalized().to_ascii_lowercase()
    }

    pub(super) fn is_prerelease(&self) -> bool {
        !self.labels.is_empty()
    }
}

fn identifiers(text: &str) -> bool {
    text.split('.').all(|identifier| {
        !identifier.is_empty()
            && identifier
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers.cmp(&other.numbers).then_with(|| {
            match (self.labels.is_empty(), other.labels.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => compare_labels(&self.labels, &other.labels),
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

/// SemVer 2.0.0 precedence: numeric labels compare as numbers and sort
/// before alphanumeric ones, which NuGet compares without case.
fn compare_labels(left: &[String], right: &[String]) -> Ordering {
    let number = |label: &str| {
        label
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| label.parse::<u64>().ok())
            .flatten()
    };
    for (left, right) in left.iter().zip(right) {
        let order = match (number(left), number(right)) {
            (Some(left), Some(right)) => left.cmp(&right),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => left.to_ascii_lowercase().cmp(&right.to_ascii_lowercase()),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    left.len().cmp(&right.len())
}

/// What registrations and search need beyond the version row's columns,
/// stored as the version's metadata in the shape registrations serve it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Registration {
    /// The full version, with label case and build metadata as published.
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub require_license_acceptance: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_groups: Vec<DependencyGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub package_types: Vec<PackageType>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DependencyGroup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_framework: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<Dependency>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Dependency {
    pub id: String,
    /// The manifest's version range, which clients parse themselves. Without
    /// one, any version satisfies the dependency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
}

/// A declared package type, in the shape search results use.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PackageType {
    pub name: String,
}

/// A package's manifest: the version row's columns, its registration
/// metadata and the manifest text that `.nuspec` downloads return.
#[derive(Debug)]
pub(super) struct Manifest {
    /// The package id as the manifest spells it.
    pub id: String,
    pub version: Version,
    pub authors: String,
    pub description: String,
    pub summary: Option<String>,
    pub project_url: Option<String>,
    pub license_expression: Option<String>,
    pub registration: Registration,
    pub nuspec: String,
}

impl Manifest {
    /// Reads the one `.nuspec` at the root of a `.nupkg`.
    pub(super) fn from_package(package: &[u8]) -> Result<Self, String> {
        Self::parse(read_nuspec(package)?)
    }

    pub(super) fn parse(nuspec: String) -> Result<Self, String> {
        let fields = Fields::read(&nuspec)?;
        let id = fields
            .text("id")
            .ok_or("the .nuspec manifest names no package id")?;
        if !valid_id(id) {
            return Err(format!("{id:?} is not a valid NuGet package id"));
        }
        let written = fields
            .text("version")
            .ok_or("the .nuspec manifest names no version")?;
        let version = Version::parse(written)
            .ok_or_else(|| format!("{written:?} is not a valid NuGet version"))?;
        let description = fields.text("description").unwrap_or_default().to_owned();
        if description.chars().count() > MAX_DESCRIPTION_CHARS {
            return Err(format!(
                "the description is longer than {MAX_DESCRIPTION_CHARS} characters"
            ));
        }
        let title = fields.text("title").map(str::to_owned);
        if title
            .as_deref()
            .is_some_and(|title| title.chars().count() > MAX_TITLE_CHARS)
        {
            return Err(format!(
                "the title is longer than {MAX_TITLE_CHARS} characters"
            ));
        }
        let license_expression = (fields.license_type.as_deref() == Some("expression"))
            .then(|| fields.text("license").map(str::to_owned))
            .flatten();
        let tags = fields
            .text("tags")
            .map(|tags| {
                tags.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                    .filter(|tag| !tag.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let registration = Registration {
            version: version.full(),
            title,
            tags,
            license_url: fields.text("licenseUrl").map(str::to_owned),
            icon_url: fields.text("iconUrl").map(str::to_owned),
            require_license_acceptance: fields
                .text("requireLicenseAcceptance")
                .is_some_and(|value| value.eq_ignore_ascii_case("true")),
            dependency_groups: fields.dependency_groups.clone(),
            package_types: fields.package_types.clone(),
        };
        Ok(Self {
            id: id.to_owned(),
            version,
            authors: fields.text("authors").unwrap_or_default().to_owned(),
            description,
            summary: fields.text("summary").map(str::to_owned),
            project_url: fields.text("projectUrl").map(str::to_owned),
            license_expression,
            registration,
            nuspec,
        })
    }
}

/// The `package/metadata` children of a manifest, by local name, so every
/// nuspec schema namespace reads alike.
#[derive(Default)]
struct Fields {
    text: Vec<(String, String)>,
    license_type: Option<String>,
    dependency_groups: Vec<DependencyGroup>,
    package_types: Vec<PackageType>,
}

fn unreadable<E>(_: E) -> String {
    "the .nuspec manifest cannot be read".to_owned()
}

fn malformed<E>(_: E) -> String {
    "the .nuspec manifest is not well-formed XML".to_owned()
}

impl Fields {
    fn read(nuspec: &str) -> Result<Self, String> {
        let mut reader = Reader::from_str(nuspec);
        reader.config_mut().trim_text(true);
        reader.config_mut().expand_empty_elements = true;
        let mut fields = Self::default();
        let mut path: Vec<String> = Vec::new();
        // Dependencies outside any group apply to every framework.
        let mut ungrouped = DependencyGroup::default();
        let mut saw_metadata = false;
        loop {
            match reader.read_event().map_err(malformed)? {
                Event::Start(element) => {
                    path.push(String::from_utf8_lossy(element.local_name().as_ref()).into_owned());
                    let attribute = |wanted: &str| -> Result<Option<String>, String> {
                        for attribute in element.attributes() {
                            let attribute = attribute.map_err(malformed)?;
                            if attribute.key.local_name().as_ref() == wanted.as_bytes() {
                                let value = attribute.unescape_value().map_err(malformed)?;
                                let value = value.trim();
                                return Ok((!value.is_empty()).then(|| value.to_owned()));
                            }
                        }
                        Ok(None)
                    };
                    let names: Vec<&str> = path.iter().map(String::as_str).collect();
                    match names.as_slice() {
                        ["package", "metadata"] => saw_metadata = true,
                        ["package", "metadata", "license"] => {
                            fields.license_type = attribute("type")?;
                        }
                        ["package", "metadata", "dependencies", "group"] => {
                            fields.dependency_groups.push(DependencyGroup {
                                target_framework: attribute("targetFramework")?,
                                dependencies: Vec::new(),
                            });
                        }
                        [
                            "package",
                            "metadata",
                            "dependencies",
                            within @ ..,
                            "dependency",
                        ] if matches!(within, [] | ["group"]) => {
                            let dependency = Dependency {
                                id: attribute("id")?
                                    .ok_or("a .nuspec dependency names no package id")?,
                                range: attribute("version")?,
                            };
                            match (within, fields.dependency_groups.last_mut()) {
                                (["group"], Some(group)) => group.dependencies.push(dependency),
                                _ => ungrouped.dependencies.push(dependency),
                            }
                        }
                        ["package", "metadata", "packageTypes", "packageType"] => {
                            if let Some(name) = attribute("name")? {
                                fields.package_types.push(PackageType { name });
                            }
                        }
                        _ => {}
                    }
                }
                Event::Text(text) => fields.push_text(&path, &text.unescape().map_err(malformed)?),
                Event::CData(text) => fields.push_text(&path, &text.decode().map_err(malformed)?),
                Event::End(_) => {
                    path.pop();
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if !saw_metadata {
            return Err("the .nuspec manifest has no package metadata".into());
        }
        if !ungrouped.dependencies.is_empty() {
            fields.dependency_groups.insert(0, ungrouped);
        }
        Ok(fields)
    }

    fn push_text(&mut self, path: &[String], text: &str) {
        let [package, metadata, name] = path else {
            return;
        };
        if package != "package" || metadata != "metadata" {
            return;
        }
        match self.text.iter_mut().find(|(field, _)| field == name) {
            Some((_, value)) => value.push_str(text),
            None => self.text.push((name.clone(), text.to_owned())),
        }
    }

    fn text(&self, name: &str) -> Option<&str> {
        self.text
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
    }
}

fn read_nuspec(package: &[u8]) -> Result<String, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(package))
        .map_err(|_| "the package is not a .nupkg zip archive".to_owned())?;
    let manifests: Vec<usize> = (0..archive.len())
        .filter(|&index| {
            archive.name_for_index(index).is_some_and(|name| {
                !name.contains(['/', '\\']) && name.to_ascii_lowercase().ends_with(".nuspec")
            })
        })
        .collect();
    let [index] = manifests[..] else {
        return Err(if manifests.is_empty() {
            "the package holds no .nuspec manifest at its root".into()
        } else {
            "the package holds more than one .nuspec manifest at its root".into()
        });
    };
    let too_large = format!(
        "the .nuspec manifest is larger than {} KiB",
        MAX_NUSPEC_BYTES / 1024
    );
    let entry = archive.by_index(index).map_err(unreadable)?;
    if entry.size() > MAX_NUSPEC_BYTES {
        return Err(too_large);
    }
    // The declared size can understate the data; the read stops past the bound.
    let mut bytes = Vec::new();
    entry
        .take(MAX_NUSPEC_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_NUSPEC_BYTES {
        return Err(too_large);
    }
    let text =
        String::from_utf8(bytes).map_err(|_| "the .nuspec manifest is not UTF-8".to_owned())?;
    Ok(match text.strip_prefix('\u{feff}') {
        Some(text) => text.to_owned(),
        None => text,
    })
}
