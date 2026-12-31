use super::*;
use std::io::Cursor;

fn parse(input: &str) -> Vec<ManifestEntry> {
    parse_manifest(Cursor::new(input)).unwrap()
}

#[test]
fn literal_paths() {
    let entries = parse("src/main.rs\nREADME.md\n");
    assert_eq!(entries.len(), 2);
    assert!(matches!(&entries[0], ManifestEntry::Path(p) if p == &PathBuf::from("src/main.rs")));
    assert!(matches!(&entries[1], ManifestEntry::Path(p) if p == &PathBuf::from("README.md")));
}

#[test]
fn glob_patterns() {
    let entries = parse("src/**/*.rs\n*.toml\ndata/[0-9].csv\nlib/{a,b}.rs\n");
    assert_eq!(entries.len(), 4);
    for entry in &entries {
        assert!(matches!(entry, ManifestEntry::Glob(_)));
    }
}

#[test]
fn question_mark_is_glob() {
    let entries = parse("file?.txt\n");
    assert_eq!(entries.len(), 1);
    assert!(matches!(&entries[0], ManifestEntry::Glob(_)));
}

#[test]
fn skips_blank_lines() {
    let entries = parse("\n\nsrc/main.rs\n\n\n");
    assert_eq!(entries.len(), 1);
    assert!(matches!(&entries[0], ManifestEntry::Path(_)));
}

#[test]
fn skips_comment_lines() {
    let entries = parse("# This is a comment\nsrc/main.rs\n  # indented comment\nREADME.md\n");
    assert_eq!(entries.len(), 2);
}

#[test]
fn mixed_entries() {
    let input = "\
# CI manifest
src/main.rs
src/**/*.rs

# Config files
*.toml
Cargo.lock
";
    let entries = parse(input);
    assert_eq!(entries.len(), 4);
    assert!(matches!(&entries[0], ManifestEntry::Path(p) if p == &PathBuf::from("src/main.rs")));
    assert!(matches!(&entries[1], ManifestEntry::Glob(_)));
    assert!(matches!(&entries[2], ManifestEntry::Glob(_)));
    assert!(matches!(&entries[3], ManifestEntry::Path(p) if p == &PathBuf::from("Cargo.lock")));
}

#[test]
fn empty_input() {
    let entries = parse("");
    assert!(entries.is_empty());
}

#[test]
fn only_comments_and_blanks() {
    let entries = parse("# comment\n\n# another\n\n");
    assert!(entries.is_empty());
}

#[test]
fn trims_whitespace() {
    let entries = parse("  src/main.rs  \n  *.toml  \n");
    assert_eq!(entries.len(), 2);
    assert!(matches!(&entries[0], ManifestEntry::Path(p) if p == &PathBuf::from("src/main.rs")));
    assert!(matches!(&entries[1], ManifestEntry::Glob(_)));
}

#[test]
fn invalid_glob_returns_error() {
    let result = parse_manifest(Cursor::new("[invalid\n"));
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, CrabError::ManifestParse { line: 1, .. }));
}

#[test]
fn rejects_oversized_line_before_materializing_unbounded_input() {
    let input = "x".repeat(MAX_MANIFEST_LINE_BYTES + 1);
    let error = parse_manifest(Cursor::new(input)).unwrap_err();
    assert!(
        matches!(error, CrabError::Io(source) if source.kind() == std::io::ErrorKind::InvalidData)
    );
}

#[test]
fn rejects_excessive_entry_count() {
    let input = (0..=MAX_MANIFEST_ENTRIES)
        .map(|index| format!("file-{index}\n"))
        .collect::<String>();
    let error = parse_manifest(Cursor::new(input)).unwrap_err();
    assert!(matches!(error, CrabError::Configuration { key, .. } if key == "manifest entry count"));
}
