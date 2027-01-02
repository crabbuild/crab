use super::*;

#[cfg(not(feature = "gix-pathmatch"))]
use super::tracked::{matches_any_pattern, parse_crab_patterns};

#[cfg(not(feature = "gix-pathmatch"))]
#[test]
fn parse_crab_patterns_extracts_filter_lines() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n*.txt text\n",
    )
    .unwrap();

    let patterns = parse_crab_patterns(dir.path()).unwrap();
    assert_eq!(patterns, vec!["*.bin"]);
}

#[cfg(not(feature = "gix-pathmatch"))]
#[test]
fn parse_crab_patterns_empty_when_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let patterns = parse_crab_patterns(dir.path()).unwrap();
    assert!(patterns.is_empty());
}

#[cfg(not(feature = "gix-pathmatch"))]
#[test]
fn matches_star_ext() {
    assert!(matches_any_pattern(
        Path::new("data.bin"),
        &["*.bin".into()]
    ));
    assert!(!matches_any_pattern(
        Path::new("data.txt"),
        &["*.bin".into()]
    ));
}

#[cfg(not(feature = "gix-pathmatch"))]
#[test]
fn matches_double_star() {
    assert!(matches_any_pattern(
        Path::new("sub/dir/data.bin"),
        &["**/*.bin".into()]
    ));
}

#[test]
fn format_bytes_units() {
    assert_eq!(format_bytes(500), "500 B");
    assert_eq!(format_bytes(1536), "1.5 KB");
    assert_eq!(format_bytes(1_048_576), "1.0 MB");
}
