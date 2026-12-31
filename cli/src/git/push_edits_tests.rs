use super::*;

fn spec(force: bool, src: &str, dst: &str) -> PushSpec {
    PushSpec {
        force,
        src: src.to_owned(),
        dst: dst.to_owned(),
    }
}

fn sha(byte: u8) -> String {
    std::iter::repeat(byte)
        .take(20)
        .fold(String::new(), |mut s, b| {
            use std::fmt::Write;
            let _ = write!(s, "{b:02x}");
            s
        })
}

#[test]
fn delete_refspec_produces_delete_change() {
    // `push :refs/heads/old` — empty src, delete the ref.
    let specs = vec![spec(false, "", "refs/heads/old")];
    let edits = build_ref_edits(&specs, &HashMap::new(), &HashMap::new()).expect("build");
    assert_eq!(edits.len(), 1);
    assert!(is_delete(&edits[0]));
    match &edits[0].change {
        Change::Delete { expected, .. } => {
            assert_eq!(*expected, PreviousValue::Any);
        }
        _ => panic!("expected Delete"),
    }
}

#[test]
fn delete_with_known_prior_tip_uses_match() {
    // Known prior tip tightens the precondition so a concurrent
    // update rejects the delete.
    let specs = vec![spec(false, "", "refs/heads/old")];
    let mut prior = HashMap::new();
    prior.insert("refs/heads/old".to_owned(), sha(0xab));
    let edits = build_ref_edits(&specs, &HashMap::new(), &prior).expect("build");
    match &edits[0].change {
        Change::Delete {
            expected: PreviousValue::MustExistAndMatch(_),
            ..
        } => {}
        other => panic!("expected Delete with MustExistAndMatch, got {other:?}"),
    }
}

#[test]
fn new_ref_uses_must_not_exist() {
    // `push refs/heads/main:refs/heads/main` for a ref the
    // remote has never seen — MustNotExist seals the create
    // against a concurrent push creating the same ref.
    let specs = vec![spec(false, "refs/heads/main", "refs/heads/main")];
    let mut sha_map = HashMap::new();
    sha_map.insert("refs/heads/main".to_owned(), sha(0x11));
    let edits = build_ref_edits(&specs, &sha_map, &HashMap::new()).expect("build");
    match &edits[0].change {
        Change::Update {
            expected: PreviousValue::MustNotExist,
            ..
        } => {}
        other => panic!("expected Update with MustNotExist, got {other:?}"),
    }
}

#[test]
fn existing_ref_uses_must_exist_and_match() {
    let specs = vec![spec(false, "refs/heads/main", "refs/heads/main")];
    let mut sha_map = HashMap::new();
    sha_map.insert("refs/heads/main".to_owned(), sha(0x22));
    let mut prior = HashMap::new();
    prior.insert("refs/heads/main".to_owned(), sha(0x11));
    let edits = build_ref_edits(&specs, &sha_map, &prior).expect("build");
    match &edits[0].change {
        Change::Update {
            expected: PreviousValue::MustExistAndMatch(_),
            ..
        } => {}
        other => panic!("expected Update with MustExistAndMatch, got {other:?}"),
    }
}

#[test]
fn malformed_prior_tip_is_rejected() {
    let specs = vec![spec(false, "refs/heads/main", "refs/heads/main")];
    let mut sha_map = HashMap::new();
    sha_map.insert("refs/heads/main".to_owned(), sha(0x22));
    let prior = HashMap::from([("refs/heads/main".to_owned(), "invalid".to_owned())]);

    let error = build_ref_edits(&specs, &sha_map, &prior).unwrap_err();

    assert!(error.to_string().contains("invalid SHA"));
}

#[test]
fn malformed_prior_tip_rejects_delete() {
    let specs = vec![spec(false, "", "refs/heads/old")];
    let prior = HashMap::from([("refs/heads/old".to_owned(), "invalid".to_owned())]);

    let error = build_ref_edits(&specs, &HashMap::new(), &prior).unwrap_err();

    assert!(error.to_string().contains("invalid SHA"));
}

#[test]
fn force_push_uses_any_precondition() {
    let specs = vec![spec(true, "refs/heads/main", "refs/heads/main")];
    let mut sha_map = HashMap::new();
    sha_map.insert("refs/heads/main".to_owned(), sha(0x33));
    let mut prior = HashMap::new();
    prior.insert("refs/heads/main".to_owned(), sha(0x11));
    let edits = build_ref_edits(&specs, &sha_map, &prior).expect("build");
    match &edits[0].change {
        Change::Update {
            expected: PreviousValue::Any,
            ..
        } => {}
        other => panic!("expected Update with Any for force push, got {other:?}"),
    }
}

#[test]
fn invalid_ref_name_rejected() {
    // `HEAD..` is not a valid full ref name.
    let specs = vec![spec(false, "refs/heads/main", "invalid..name")];
    let mut sha_map = HashMap::new();
    sha_map.insert("refs/heads/main".to_owned(), sha(0x44));
    let err = build_ref_edits(&specs, &sha_map, &HashMap::new()).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("invalid ref name"), "unexpected error: {msg}");
}

#[test]
fn missing_sha_in_map_rejected() {
    let specs = vec![spec(false, "refs/heads/main", "refs/heads/main")];
    let err = build_ref_edits(&specs, &HashMap::new(), &HashMap::new()).unwrap_err();
    assert!(err.to_string().contains("missing resolved SHA"));
}

#[test]
fn consolidation_rejects_duplicate_ref() {
    let specs = vec![
        spec(false, "refs/heads/main", "refs/heads/main"),
        spec(true, "refs/heads/main", "refs/heads/main"),
    ];
    let mut sha_map = HashMap::new();
    sha_map.insert("refs/heads/main".to_owned(), sha(0x55));
    let edits = build_ref_edits(&specs, &sha_map, &HashMap::new()).expect("build");
    // Two edits for the same ref — consolidation must reject.
    let err = validate_edit_set(&edits).unwrap_err();
    assert!(err.to_string().contains("conflicting ref edits"));
}

#[test]
fn consolidation_accepts_disjoint_edits() {
    let specs = vec![
        spec(false, "refs/heads/main", "refs/heads/main"),
        spec(false, "", "refs/heads/old"),
    ];
    let mut sha_map = HashMap::new();
    sha_map.insert("refs/heads/main".to_owned(), sha(0x66));
    let edits = build_ref_edits(&specs, &sha_map, &HashMap::new()).expect("build");
    validate_edit_set(&edits).expect("disjoint edits must validate");
}

#[test]
fn dst_name_matches_input() {
    let specs = vec![spec(false, "", "refs/heads/old")];
    let edits = build_ref_edits(&specs, &HashMap::new(), &HashMap::new()).unwrap();
    assert_eq!(dst_name(&edits[0]), "refs/heads/old");
}
