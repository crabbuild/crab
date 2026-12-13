use super::*;

#[test]
fn stage_name_accepts_valid_names() {
    for valid in [
        "clean",
        "train_v2",
        "a",
        "Stage-Name-123",
        "_underscored",
        "a234567890123456789012345678901234567890123456789012345678901234",
    ] {
        let parsed = StageName::parse(valid)
            .unwrap_or_else(|e| panic!("expected '{valid}' to parse, got {e}"));
        assert_eq!(parsed.as_str(), valid);
    }
}

#[test]
fn stage_name_rejects_invalid_names() {
    let too_long = "a".repeat(65);
    let invalid: &[&str] = &[
        "",
        &too_long,
        "with space",
        "with/slash",
        "with:colon",
        "123starts-with-digit",
        "-starts-with-dash",
        "cafe\u{301}",
    ];
    for name in invalid {
        let err = StageName::parse(name)
            .err()
            .unwrap_or_else(|| panic!("expected '{name}' to be rejected"));
        assert!(
            matches!(err, WorkflowError::StageNameInvalid { .. }),
            "wrong error variant for '{name}': {err}"
        );
    }
}

#[test]
fn stage_name_display_and_as_ref() {
    let name = StageName::parse("train").unwrap();
    assert_eq!(name.to_string(), "train");
    assert_eq!(<StageName as AsRef<str>>::as_ref(&name), "train");
}

#[test]
fn stage_name_accepts_expanded_names() {
    for valid in [
        "preprocess@raw_a",
        "train@0",
        "build@uk",
        "train@resnet-imagenet",
        "_stage@suffix-123",
        "a@b",
    ] {
        let parsed = StageName::parse(valid)
            .unwrap_or_else(|e| panic!("expected '{valid}' to parse, got {e}"));
        assert_eq!(parsed.as_str(), valid);
        assert!(parsed.is_expanded());
    }
}

#[test]
fn stage_name_expanded_rejects_invalid() {
    let invalid: &[&str] = &[
        "a@b@c",
        "@suffix",
        "base@",
        "base@suf fix",
        "base@suf/fix",
        "123@suffix",
        &format!("base@{}", "a".repeat(65)),
    ];
    for name in invalid {
        let err = StageName::parse(name)
            .err()
            .unwrap_or_else(|| panic!("expected '{name}' to be rejected"));
        assert!(
            matches!(err, WorkflowError::StageNameInvalid { .. }),
            "wrong error variant for '{name}': {err}"
        );
    }
}

#[test]
fn stage_name_expanded_total_length_cap() {
    let base = "a".repeat(64);
    let suffix = "b".repeat(64);
    let name = format!("{base}@{suffix}");
    assert_eq!(name.len(), 129);
    let err = StageName::parse(&name).unwrap_err();
    assert!(matches!(err, WorkflowError::StageNameInvalid { .. }));

    let base = "a".repeat(63);
    let suffix = "b".repeat(64);
    let name = format!("{base}@{suffix}");
    assert_eq!(name.len(), 128);
    StageName::parse(&name).expect("128-byte expanded name should parse");
}

#[test]
fn stage_name_base_name_splits_expansion_suffix() {
    let base = StageName::parse("train").unwrap();
    assert_eq!(base.base_name(), "train");

    let expanded = StageName::parse("preprocess@raw_a").unwrap();
    assert!(expanded.is_expanded());
    assert_eq!(expanded.base_name(), "preprocess");
}

#[test]
fn parse_effective_accepts_dotted_segments() {
    let parsed = StageName::parse_effective("data.clean").unwrap();
    assert_eq!(parsed.as_str(), "data.clean");
}

#[test]
fn parse_effective_rejects_empty_dotted_segments() {
    let err = StageName::parse_effective("data..clean").unwrap_err();
    assert!(matches!(err, WorkflowError::StageNameInvalid { .. }));
}

#[test]
fn from_joined_validates_prefix_segments() {
    let leaf = StageName::parse("clean").unwrap();
    let joined = StageName::from_joined("data.prep", &leaf).unwrap();
    assert_eq!(joined.as_str(), "data.prep.clean");

    let err = StageName::from_joined("1bad", &leaf).unwrap_err();
    assert!(matches!(err, WorkflowError::StageNameInvalid { .. }));
}
