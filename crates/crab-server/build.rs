use std::fmt::Write as _;
use std::path::Path;

#[path = "../build/service_metadata.rs"]
mod service_metadata;
mod ui_assets;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    service_metadata::emit("../build/service_metadata.rs")?;
    let manifest = std::env::var("CARGO_MANIFEST_DIR")?;
    // The CLI and management endpoint must report the same SDK as the binary.
    let lock = Path::new(&manifest).join("../../Cargo.lock");
    println!("cargo:rerun-if-changed={}", lock.display());
    let packages = std::fs::read_to_string(lock)?.parse::<toml::Table>()?;
    let mut versions = packages
        .get("package")
        .and_then(toml::Value::as_array)
        .ok_or("missing locked packages")?
        .iter()
        .filter(|p| p.get("name").and_then(toml::Value::as_str) == Some("cellar-main"))
        .filter_map(|p| Some((p.get("version")?.as_str()?, p.get("source"))));
    let (version, source) = versions.next().ok_or("missing locked cellar-main")?;
    if versions.next().is_some() {
        return Err("multiple locked cellar-main versions".into());
    }
    // A Git revision still carries the version of the release before it.
    let revision = source
        .and_then(toml::Value::as_str)
        .and_then(|source| source.rsplit_once('#')?.1.get(..9));
    let version = revision.map_or(version.into(), |revision| format!("{version}+{revision}"));
    println!("cargo:rustc-env=CRAB_CELLAR_VERSION={version}");
    let root = Path::new(&manifest).join("../../packages/ui/dist");
    println!("cargo:rerun-if-changed={}", root.display());
    if !root.join("index.html").is_file() {
        return Err("build the React application first: npm ci --prefix packages/ui && npm run build --prefix packages/ui".into());
    }
    if std::fs::symlink_metadata(&root)?.file_type().is_symlink() {
        return Err("frontend output directory cannot be a symlink".into());
    }
    let root = root.canonicalize()?;
    let workspace = Path::new(&manifest).join("../..").canonicalize()?;
    let identity = ui_assets::verify(&workspace, &root)?;
    println!("cargo:rustc-env=CRAB_UI_MANIFEST_SHA256={identity}");
    let mut pending = vec![root.clone()];
    let mut files = Vec::new();
    while let Some(path) = pending.pop() {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err("frontend assets cannot contain symlinks".into());
            }
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    let mut generated = String::from("pub(crate) const ASSETS: &[(&str, &[u8])] = &[\n");
    for path in files {
        if path == root.join(ui_assets::MANIFEST) {
            continue;
        }
        let relative = path
            .strip_prefix(&root)?
            .to_string_lossy()
            .replace('\\', "/");
        writeln!(
            generated,
            "({relative:?}, include_bytes!({:?})),",
            path.to_string_lossy()
        )?;
    }
    generated.push_str("];\n");
    std::fs::write(
        Path::new(&std::env::var("OUT_DIR")?).join("assets.rs"),
        generated,
    )?;
    Ok(())
}
