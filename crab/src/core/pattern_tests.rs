use super::*;

fn s(v: &str) -> String {
    v.to_owned()
}

#[test]
fn single_star_matches_extension() {
    let f = build_filter(&[s("*.bin")], &[]).unwrap();
    assert!(f.matches("model.bin"));
    assert!(f.matches("weights.bin"));
    assert!(!f.matches("model.txt"));
    // globset's `*` matches across separators, consistent with
    // .gitattributes pathspec behavior for bare extension globs.
    assert!(f.matches("dir/model.bin"));
}

#[test]
fn double_star_matches_across_components() {
    let f = build_filter(&[s("**/*.bin")], &[]).unwrap();
    assert!(f.matches("model.bin"));
    assert!(f.matches("models/v1/model.bin"));
    assert!(f.matches("deep/nested/path/weights.bin"));
    assert!(!f.matches("models/v1/model.txt"));
}

#[test]
fn question_mark_matches_single_char() {
    let f = build_filter(&[s("file?.txt")], &[]).unwrap();
    assert!(f.matches("file1.txt"));
    assert!(f.matches("fileA.txt"));
    assert!(!f.matches("file12.txt"));
    assert!(!f.matches("file.txt"));
}

#[test]
fn exclude_subtracts_from_include() {
    let f = build_filter(&[s("**/*.bin")], &[s("**/archive/**")]).unwrap();
    assert!(f.matches("models/v1/model.bin"));
    assert!(!f.matches("models/archive/old.bin"));
}

#[test]
fn empty_include_matches_nothing() {
    let f = build_filter(&[], &[]).unwrap();
    assert!(!f.matches("anything.txt"));
    assert!(!f.matches(""));
}

#[test]
fn empty_exclude_excludes_nothing() {
    let f = build_filter(&[s("**/*")], &[]).unwrap();
    assert!(f.matches("any/path/file.txt"));
}

#[test]
fn multiple_include_patterns_compose() {
    let f = build_filter(&[s("*.bin"), s("*.safetensors")], &[]).unwrap();
    assert!(f.matches("model.bin"));
    assert!(f.matches("weights.safetensors"));
    assert!(!f.matches("readme.md"));
}

#[test]
fn multiple_exclude_patterns_compose() {
    let f = build_filter(&[s("**/*")], &[s("*.log"), s("**/tmp/**")]).unwrap();
    assert!(f.matches("src/main.rs"));
    assert!(!f.matches("debug.log"));
    assert!(!f.matches("build/tmp/cache.bin"));
}

#[test]
fn invalid_pattern_returns_error() {
    let result = build_filter(&[s("[invalid")], &[]);
    assert!(result.is_err());
}

#[test]
fn directory_prefix_pattern() {
    let f = build_filter(&[s("models/**")], &[]).unwrap();
    assert!(f.matches("models/v1/weights.bin"));
    assert!(f.matches("models/config.json"));
    assert!(!f.matches("data/models/weights.bin"));
}
