use std::fmt::Write as _;
use std::path::Path;

#[path = "../build/service_metadata.rs"]
mod service_metadata;
#[path = "build/ui_assets.rs"]
mod ui_assets;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    service_metadata::emit("../build/service_metadata.rs")?;
    let manifest = std::env::var("CARGO_MANIFEST_DIR")?;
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
