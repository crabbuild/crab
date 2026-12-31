mod format;
mod inputs;
mod layout;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn sources() -> Result<Vec<PathBuf>> {
    let output = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "*.rs",
            ":(exclude)vendor/**",
        ])
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8(output.stderr)?.into());
    }
    let mut files: Vec<_> = std::str::from_utf8(&output.stdout)?
        .split_terminator('\0')
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::env::set_current_dir(root)?;
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [cmd, roots @ ..] if cmd == "source-inputs" && !roots.is_empty() => inputs::trace(roots),
        [cmd] if cmd == "layout" => layout::check(&sources()?),
        [cmd] if cmd == "format" => format::run(false),
        [cmd, flag] if cmd == "format" && flag == "--check" => format::run(true),
        _ => Err("usage: cargo check-layout | cargo format [--check] | cargo xtask source-inputs <targets...>".into()),
    }
}
