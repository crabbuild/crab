use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn conflicts(files: &[PathBuf]) -> Vec<&Path> {
    let directories: BTreeSet<_> = files
        .iter()
        .flat_map(|path| path.ancestors().skip(1))
        .collect();
    files
        .iter()
        .filter(|file| directories.contains(file.with_extension("").as_path()))
        .map(PathBuf::as_path)
        .collect()
}

fn leaf_roots(files: &[PathBuf]) -> Vec<&Path> {
    // A child can be a file or another component. Neither a sibling suite
    // nor its nested tests make the owner a production component.
    let mut components = BTreeSet::new();
    let mut roots = Vec::new();
    for path in files {
        if !path.iter().any(|part| part == "src") {
            continue;
        }
        let child = if path.ends_with("mod.rs") {
            roots.push(path.as_path());
            path.parent()
        } else {
            Some(path.as_path())
        };
        let Some(child) = child else { continue };
        let Some(stem) = child.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        if stem != "tests"
            && !stem.ends_with("_tests")
            && let Some(parent) = child.parent()
        {
            components.insert(parent);
        }
    }
    roots.retain(|path| path.parent().is_some_and(|dir| !components.contains(dir)));
    roots
}

pub(super) fn check(files: &[PathBuf]) -> super::Result<()> {
    let invalid = conflicts(files);
    for file in &invalid {
        eprintln!(
            "{} conflicts with Rust sources under {}/",
            file.display(),
            file.with_extension("").display()
        );
    }
    let leaves = leaf_roots(files);
    for file in &leaves {
        eprintln!("{} has no production children", file.display());
    }
    if !invalid.is_empty() || !leaves.is_empty() {
        return Err("use feature/mod.rs for components or feature_tests.rs for leaf tests".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_sibling_tests_and_components() {
        let files = [
            "leaf.rs",
            "leaf_tests.rs",
            "api/mod.rs",
            "api/routes.rs",
            "tests/push/main.rs",
        ]
        .map(PathBuf::from);
        assert!(conflicts(&files).is_empty());
    }

    #[test]
    fn leaves_with_only_unit_tests_use_sibling_files() {
        let files = [
            "src/api/mod.rs",
            "src/api/routes/mod.rs",
            "src/api/routes/tests/mod.rs",
            "src/api/routes/tests/requests.rs",
            "src/api/routes/token_tests.rs",
            "src/auth/mod.rs",
            "tests/common/mod.rs",
        ]
        .map(PathBuf::from);
        assert_eq!(
            leaf_roots(&files),
            [
                Path::new("src/api/routes/mod.rs"),
                Path::new("src/auth/mod.rs")
            ]
        );
    }

    #[test]
    fn reports_children_even_when_only_nested_tests_exist() {
        let files = ["leaf.rs", "leaf/tests/case.rs", "api.rs", "api/routes.rs"].map(PathBuf::from);
        assert_eq!(
            conflicts(&files),
            [Path::new("leaf.rs"), Path::new("api.rs")]
        );
    }
}
