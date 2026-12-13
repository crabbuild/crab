use super::*;

#[test]
fn every_code_has_explanation() {
    for code in ALL_CODES {
        assert!(lookup(code).is_some(), "missing explanation for {code}");
    }
}

#[test]
fn explanations_are_non_empty() {
    for code in ALL_CODES {
        let exp = lookup(code).unwrap();
        assert!(!exp.summary.is_empty(), "{code} has empty summary");
        assert!(!exp.causes.is_empty(), "{code} has empty causes");
        assert!(!exp.remediation.is_empty(), "{code} has empty remediation");
    }
}

#[test]
fn unknown_code_returns_none() {
    assert!(lookup("CRAB-E9999").is_none());
}

#[test]
fn error_code_matches_all_variants() {
    // Verify error_code() returns a code that exists in ALL_CODES
    // for a representative sample of variants.
    let samples: Vec<CrabError> = vec![
        CrabError::Cancelled,
        CrabError::Internal("test".into()),
        CrabError::Protocol("test".into()),
        CrabError::NoCredentials,
        CrabError::RepositoryNotInitialized {
            url: "crab://bucket/repo".into(),
        },
        CrabError::StagingLocked { holder_pid: None },
    ];
    for err in &samples {
        let code = error_code(err);
        assert!(
            ALL_CODES.contains(&code),
            "error_code returned {code} which is not in ALL_CODES"
        );
    }
}

#[test]
fn render_includes_code_and_catalog_lookup_for_generic_errors() {
    let err = CrabError::Cancelled;
    let msg = render(&err);
    assert!(
        msg.text.contains("CRAB-E0090"),
        "missing code in render output"
    );
    assert!(
        msg.text.contains("crab errors CRAB-E0090"),
        "missing catalog lookup in render output"
    );
}

#[test]
fn render_includes_action_and_docs_for_setup_errors() {
    let err = CrabError::NoCredentials;
    let msg = render(&err);

    assert!(msg.text.contains("crab doctor"));
    assert!(
        msg.text
            .contains("https://crab.build/docs/cli/authentication/")
    );
}
