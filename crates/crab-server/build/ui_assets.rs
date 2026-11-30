use std::{collections::BTreeMap, error::Error, fs, path::Path};

use serde::Deserialize;
use sha2::{Digest, Sha256};

const INPUTS: &[&str] = &[
    "packages/ui/src",
    "packages/ui/.npmrc",
    "packages/ui/index.html",
    "packages/ui/package.json",
    "packages/ui/package-lock.json",
    "packages/ui/tsconfig.json",
    "packages/ui/vite.config.ts",
    "packages/ui/build-manifest.ts",
    "packages/web/crab.optimized.svg",
];
pub const MANIFEST: &str = ".crab-ui-build.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    inputs: BTreeMap<String, String>,
    assets: BTreeMap<String, String>,
}

fn collect(
    root: &Path,
    path: &Path,
    files: &mut BTreeMap<String, String>,
) -> Result<(), Box<dyn Error>> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        for entry in fs::read_dir(path)? {
            collect(root, &entry?.path(), files)?;
        }
    } else if kind.is_file() {
        let name = path
            .strip_prefix(root)?
            .to_str()
            .ok_or("UI path is not UTF-8")?
            .replace('\\', "/");
        files.insert(name, format!("{:x}", Sha256::digest(fs::read(path)?)));
    } else {
        return Err("UI build inputs and assets must be regular files, without symlinks".into());
    }
    Ok(())
}

pub fn verify(workspace: &Path, dist: &Path) -> Result<String, Box<dyn Error>> {
    let raw = fs::read(dist.join(MANIFEST)).inspect_err(|_| {
        eprintln!("UI build manifest is unavailable. Run npm run build --prefix packages/ui");
    })?;
    let saved: Manifest = serde_json::from_slice(&raw)?;
    if saved.schema != 1 || !saved.assets.contains_key("index.html") {
        return Err("UI build manifest is invalid; rebuild packages/ui".into());
    }
    let mut inputs = BTreeMap::new();
    for path in INPUTS {
        println!("cargo:rerun-if-changed={}", workspace.join(path).display());
        collect(workspace, &workspace.join(path), &mut inputs)?;
    }
    if inputs != saved.inputs {
        return Err("UI build inputs changed; run npm run build --prefix packages/ui before compiling crab-server".into());
    }
    let mut assets = BTreeMap::new();
    collect(dist, dist, &mut assets)?;
    assets.remove(MANIFEST);
    if assets != saved.assets {
        return Err("UI build assets differ from their manifest; rebuild packages/ui".into());
    }
    Ok(format!("{:x}", Sha256::digest(raw)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for path in INPUTS {
            let path = root.path().join(path);
            if path.ends_with("src") {
                fs::create_dir_all(&path).unwrap();
                fs::write(path.join("app.tsx"), "application source").unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "input").unwrap();
            }
        }
        let mut inputs = BTreeMap::new();
        for path in INPUTS {
            collect(root.path(), &root.path().join(path), &mut inputs).unwrap();
        }
        let dist = root.path().join("packages/ui/dist");
        fs::create_dir_all(&dist).unwrap();
        fs::write(dist.join("index.html"), "embedded application").unwrap();
        let mut assets = BTreeMap::new();
        collect(&dist, &dist, &mut assets).unwrap();
        fs::write(
            dist.join(MANIFEST),
            serde_json::to_vec(&serde_json::json!({
                "schema": 1, "inputs": inputs, "assets": assets,
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(verify(root.path(), &dist).unwrap().len(), 64);
        root
    }

    #[test]
    fn stale_source_cannot_be_embedded() {
        let root = fixture();
        fs::write(root.path().join("packages/ui/src/app.tsx"), "new source").unwrap();
        let error = verify(root.path(), &root.path().join("packages/ui/dist")).unwrap_err();
        assert!(error.to_string().contains("inputs changed"));
    }

    #[test]
    fn unrecorded_source_cannot_be_embedded() {
        let root = fixture();
        fs::write(root.path().join("packages/ui/src/new.tsx"), "new source").unwrap();
        assert!(verify(root.path(), &root.path().join("packages/ui/dist")).is_err());
    }

    #[test]
    fn changed_or_injected_assets_cannot_be_embedded() {
        for path in ["index.html", "injected.js"] {
            let root = fixture();
            let dist = root.path().join("packages/ui/dist");
            fs::write(dist.join(path), "unrecorded output").unwrap();
            let error = verify(root.path(), &dist).unwrap_err();
            assert!(error.to_string().contains("assets differ"));
        }
    }
}
