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
    // Pathspec `*.bin` matches across separators too (git's default).
    assert!(f.matches("dir/model.bin"));
}

#[test]
fn double_star_matches_across_components() {
    // Git pathspec treats `**/*.bin` as "nested dir / *.bin". The
    // leading `**` requires at least one directory separator, so
    // `model.bin` in the repo root does NOT match. This is
    // intentionally stricter than globset and matches git.
    let f = build_filter(&[s("**/*.bin")], &[]).unwrap();
    assert!(f.matches("models/v1/model.bin"));
    assert!(f.matches("deep/nested/path/weights.bin"));
    assert!(!f.matches("models/v1/model.txt"));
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
fn directory_prefix_pattern() {
    let f = build_filter(&[s("models/**")], &[]).unwrap();
    assert!(f.matches("models/v1/weights.bin"));
    assert!(f.matches("models/config.json"));
    assert!(!f.matches("data/models/weights.bin"));
}

#[test]
fn multiple_include_patterns_compose() {
    let f = build_filter(&[s("*.bin"), s("*.safetensors")], &[]).unwrap();
    assert!(f.matches("model.bin"));
    assert!(f.matches("weights.safetensors"));
    assert!(!f.matches("readme.md"));
}

#[test]
fn invalid_pattern_returns_error() {
    // A truly malformed pathspec is hard to construct because
    // `gix_pathspec::parse` is very permissive — empty strings are
    // the only reliable failure. Document via test so a future
    // version-bump that starts erroring on bare `*` surfaces here.
    let result = build_filter(&[String::new()], &[]);
    assert!(result.is_err(), "empty pattern should fail to parse");
}

#[test]
fn pathspec_magic_exclude_is_respected() {
    // `:(exclude)*.tmp` is git pathspec syntax for "exclude this
    // pattern from the result set". Support is inherited from
    // gix_pathspec::Search::from_specs which sorts excludes first.
    let f = build_filter(&[s("*.bin"), s(":(exclude)*.tmp")], &[]).unwrap();
    assert!(f.matches("model.bin"));
    assert!(!f.matches("build.tmp"));
}

#[test]
fn current_directory_specs_match_every_path() {
    for spec in [".", "./"] {
        let f = build_filter(&[s(spec)], &[]).unwrap();
        assert!(f.matches("model.bin"), "{spec} must match a root file");
        assert!(
            f.matches("models/v1/model.bin"),
            "{spec} must match nested files"
        );
    }
}

#[test]
fn current_directory_spec_composes_with_excludes() {
    let f = build_filter(&[s("."), s(":(exclude)*.tmp")], &[]).unwrap();
    assert!(f.matches("model.bin"));
    assert!(!f.matches("scratch.tmp"));
}
