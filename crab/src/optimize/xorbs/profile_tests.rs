use super::*;

#[test]
fn builtin_ml_profile_is_valid() {
    let p = Profile::ml();
    p.validate().unwrap();
    assert_eq!(p.target_xorb_bytes, 256 * 1024 * 1024);
    assert_eq!(p.max_xorbs_per_file, 4);
    assert_eq!(p.group_by, GroupBy::File);
    assert_eq!(p.compression, CompressionConfig::Zstd { level: 3 });
}

#[test]
fn builtin_dataset_profile_is_valid() {
    let p = Profile::dataset();
    p.validate().unwrap();
    assert_eq!(p.target_xorb_bytes, 64 * 1024 * 1024);
    assert_eq!(p.max_xorbs_per_file, u32::MAX);
    assert_eq!(p.group_by, GroupBy::Directory);
    assert_eq!(p.compression, CompressionConfig::Zstd { level: 5 });
}

#[test]
fn builtin_code_profile_is_valid() {
    let p = Profile::code();
    p.validate().unwrap();
    assert_eq!(p.target_xorb_bytes, 16 * 1024 * 1024);
    assert_eq!(p.max_xorbs_per_file, u32::MAX);
    assert_eq!(p.group_by, GroupBy::Hash);
    assert_eq!(p.compression, CompressionConfig::Zstd { level: 9 });
}

#[test]
fn journal_profile_round_trips() {
    let profile = Profile::dataset();

    let restored = Profile::from_json(&profile.to_json()).unwrap();

    assert_eq!(restored, profile);
}

#[test]
fn journal_profile_rejects_unknown_grouping() {
    let error = Profile::from_json(
        r#"{"target_xorb_bytes":67108864,"max_xorbs_per_file":4294967295,"group_by":"bucket","compression":"zstd:5"}"#,
    )
    .unwrap_err();

    assert!(error.to_string().contains("unknown grouping strategy"));
}

#[test]
fn validate_rejects_too_small() {
    let mut p = Profile::ml();
    p.target_xorb_bytes = 1024; // 1 KiB — below 4 MiB minimum
    let err = p.validate().unwrap_err();
    assert!(err.to_string().contains("E0330"));
}

#[test]
fn validate_rejects_too_large() {
    let mut p = Profile::ml();
    p.target_xorb_bytes = 3 * 1024 * 1024 * 1024; // 3 GiB — above 2 GiB max
    let err = p.validate().unwrap_err();
    assert!(err.to_string().contains("E0330"));
}

#[test]
fn validate_accepts_boundary_values() {
    let mut p = Profile::ml();
    p.target_xorb_bytes = MIN_TARGET_XORB_BYTES;
    p.validate().unwrap();

    p.target_xorb_bytes = MAX_TARGET_XORB_BYTES;
    p.validate().unwrap();
}

#[test]
fn profile_name_validation() {
    assert!(is_valid_profile_name("ml"));
    assert!(is_valid_profile_name("my-custom-profile"));
    assert!(is_valid_profile_name("a012345678901234567890123456789")); // 31 chars
    assert!(!is_valid_profile_name("")); // empty
    assert!(!is_valid_profile_name("0bad")); // starts with digit
    assert!(!is_valid_profile_name("Bad")); // uppercase
    assert!(!is_valid_profile_name("a_underscore")); // underscore
    assert!(!is_valid_profile_name(
        "a0123456789012345678901234567890" // 32 chars — too long
    ));
}

#[test]
fn reserved_names_detected() {
    assert!(is_reserved_name("ml"));
    assert!(is_reserved_name("dataset"));
    assert!(is_reserved_name("code"));
    assert!(!is_reserved_name("custom"));
}

#[test]
fn from_name_returns_builtin() {
    let cfg = OptimizeXorbsConfig::default();
    let p = Profile::from_name("ml", &cfg).unwrap();
    assert_eq!(p, Profile::ml());
}

#[test]
fn from_name_applies_override() {
    let mut cfg = OptimizeXorbsConfig::default();
    cfg.profiles.insert(
        "ml".to_string(),
        ProfileOverride {
            target_xorb_bytes: Some(128 * 1024 * 1024),
            max_xorbs_per_file: None,
            group_by: None,
            compression: None,
        },
    );
    let p = Profile::from_name("ml", &cfg).unwrap();
    assert_eq!(p.target_xorb_bytes, 128 * 1024 * 1024);
    // Other fields unchanged from ml() base.
    assert_eq!(p.max_xorbs_per_file, 4);
}

#[test]
fn from_name_unknown_profile_errors() {
    let cfg = OptimizeXorbsConfig::default();
    let err = Profile::from_name("nonexistent", &cfg).unwrap_err();
    assert!(err.to_string().contains("nonexistent"));
}

#[test]
fn profile_json_round_trip() {
    let p = Profile::ml();
    let json = p.to_json();
    assert!(json.contains("268435456")); // 256 MiB
    assert!(json.contains("file"));
}

#[test]
fn compression_parsing() {
    assert_eq!(
        parse_compression_str("none", "t").unwrap(),
        CompressionConfig::None
    );
    assert_eq!(
        parse_compression_str("lz4", "t").unwrap(),
        CompressionConfig::Lz4
    );
    assert_eq!(
        parse_compression_str("zstd:5", "t").unwrap(),
        CompressionConfig::Zstd { level: 5 }
    );
    assert_eq!(
        parse_compression_str("zstd(9)", "t").unwrap(),
        CompressionConfig::Zstd { level: 9 }
    );
    assert_eq!(
        parse_compression_str("zstd", "t").unwrap(),
        CompressionConfig::default()
    );
    assert!(parse_compression_str("brotli", "t").is_err());
}

#[test]
fn group_by_display_and_parse() {
    assert_eq!(GroupBy::File.to_string(), "file");
    assert_eq!(GroupBy::Directory.to_string(), "directory");
    assert_eq!(GroupBy::Hash.to_string(), "hash");

    assert_eq!(GroupBy::from_str_value("file"), Some(GroupBy::File));
    assert_eq!(
        GroupBy::from_str_value("directory"),
        Some(GroupBy::Directory)
    );
    assert_eq!(GroupBy::from_str_value("hash"), Some(GroupBy::Hash));
    assert_eq!(GroupBy::from_str_value("invalid"), None);
}
