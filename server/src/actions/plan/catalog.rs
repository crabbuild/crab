//! Bind planning to the same SHA-256 manifest as the offline bundle verifier.
//! This checks the server's compiled inventory. It confers no execution trust.
use super::{Check, Plan};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MANIFEST: &str = include_str!("../../../tests/actions/inputs.sha256");

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Pin {
    Archive {
        revision: String,
        archive_sha256: String,
    },
    Native {
        implementation_sha256: String,
    },
}

pub(crate) fn digest() -> String {
    format!("{:x}", Sha256::digest(MANIFEST.as_bytes()))
}

// The tags of an action that this server implements itself. The majors since v4
// changed the JavaScript runtime and inputs that planning refuses. Exact
// releases such as v4.1.0 can behave differently.
fn tags(action: &str) -> Option<&'static [&'static str]> {
    Some(match action {
        "actions/cache" | "actions/cache/restore" | "actions/cache/save" => &["v4", "v5", "v6"],
        "actions/checkout" | "actions/setup-node" | "actions/upload-artifact" => {
            &["v4", "v5", "v6", "v7"]
        }
        "actions/download-artifact" => &["v4", "v5", "v6", "v7", "v8"],
        _ => return None,
    })
}

/// Whether this server implements an action itself. No repository of the same
/// name can replace it.
pub(super) fn implements(action: &str) -> bool {
    tags(action).is_some()
}

pub(super) fn resolve(action: &str) -> Check<(&str, Pin)> {
    let pinned = action.split_once('@');
    let (action, reference, tags) = pinned
        .and_then(|(action, reference)| Some((action, reference, tags(action)?)))
        .ok_or("expected a pinned action")?;
    let name = &action["actions/".len()..];
    let archived = matches!(name, "checkout" | "setup-node");
    // A native service can implement a tag contract. An explicit commit
    // always requires the original verified tree.
    if tags.contains(&reference) && !(archived && reference == "v4") {
        // Retained plans bind the raw source below. Even comment-only edits
        // change the native pin and prevent reruns across an upgrade.
        static DIGEST: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            let implementation = concat!(
                include_str!("artifact.rs"),
                include_str!("cache.rs"),
                include_str!("setup-node.yml"),
                include_str!("../../cells/repository/actions/cache.rs"),
                include_str!("../../cells/checkout.rs"),
                include_str!("../../cells/application/artifact_transfer.rs"),
                include_str!("../../cells/application/artifact.cjs"),
                include_str!("../../cells/shell.cjs"),
                include_str!("../../cells/action_artifacts.rs"),
            );
            let mut hash = Sha256::new();
            hash.update(super::runtime::WORKSPACE);
            hash.update(super::runtime::RUNNER_TEMP);
            hash.update(implementation);
            format!("{:x}", hash.finalize())
        });
        let pin = Pin::Native {
            implementation_sha256: DIGEST.clone(),
        };
        return Ok((name, pin));
    }
    if !archived {
        return Err("action revision absent from catalog");
    }
    let mut entries = MANIFEST.lines().filter_map(|line| {
        let (checksum, file) = line.split_once("  ")?;
        let sha = file
            .strip_prefix(name)?
            .strip_prefix('-')?
            .strip_suffix(".tar.gz")?;
        Some((sha, checksum))
    });
    let (revision, checksum) = entries.next().ok_or("invalid action catalog")?;
    // The qualification installer extracts exactly one revision per action.
    // Never select the first archive if a second version makes a tag ambiguous.
    let hex =
        |s: &str, n| s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if entries.next().is_some() || !hex(revision, 40) || !hex(checksum, 64) {
        return Err("invalid action catalog");
    }
    if reference != "v4" && reference != revision {
        return Err("action revision absent from catalog");
    }
    Ok((
        name,
        Pin::Archive {
            revision: revision.into(),
            archive_sha256: checksum.into(),
        },
    ))
}

impl Plan {
    // Check before charging a new reservation. Replaying a prior submission
    // must preserve its frozen inputs even after the installed catalog changes.
    pub(crate) fn matches_catalog(&self) -> bool {
        self.catalog == digest()
            && self
                .pins
                .iter()
                .all(|(name, pin)| resolve(name).is_ok_and(|(_, expected)| expected == *pin))
    }
}

#[cfg(test)]
#[test]
fn newer_major_tags_use_the_native_implementation_and_commits_never_do() {
    for (name, last) in [
        ("cache", 6),
        ("cache/restore", 6),
        ("cache/save", 6),
        ("checkout", 7),
        ("setup-node", 7),
        ("upload-artifact", 7),
        ("download-artifact", 8),
    ] {
        let pin = |reference: &str| {
            let action = format!("actions/{name}@{reference}");
            resolve(&action).ok().map(|(short, pin)| {
                assert_eq!(short, name);
                matches!(pin, Pin::Native { .. })
            })
        };
        let archived = matches!(name, "checkout" | "setup-node");
        assert_eq!(pin("v4"), Some(!archived), "{name}");
        for major in 5..=last {
            assert_eq!(pin(&format!("v{major}")), Some(true), "{name} v{major}");
        }
        let next = format!("v{}", last + 1);
        for other in ["v3", &next, "v4.2.0", "main", "", &"a".repeat(40)] {
            assert_eq!(pin(other), None, "{name}@{other}");
        }
    }
}

#[cfg(test)]
#[test]
fn changing_an_archive_or_catalog_breaks_the_binding() {
    let mut plan = super::fixture(
        "on: workflow_dispatch\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4",
    ).unwrap();
    assert!(plan.matches_catalog());
    let original = plan.catalog.clone();
    plan.catalog.clear();
    assert!(!plan.matches_catalog());
    plan.catalog = original;
    let Pin::Archive { archive_sha256, .. } = plan.pins.get_mut("actions/checkout@v4").unwrap()
    else {
        panic!()
    };
    archive_sha256.clear();
    assert!(!plan.matches_catalog());
}
