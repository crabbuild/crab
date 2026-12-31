use super::*;

#[test]
fn pointer_compare_succeeds_for_identical_bytes() {
    let pointer = LfsPointer {
        oid: [7; 32],
        size: 9,
        extensions: Vec::new(),
    }
    .serialize();

    assert_eq!(
        pointer_compare(&pointer, &pointer).unwrap(),
        std::process::ExitCode::SUCCESS
    );
}

#[test]
fn pointer_compare_fails_for_different_bytes() {
    let generated = LfsPointer {
        oid: [7; 32],
        size: 9,
        extensions: Vec::new(),
    }
    .serialize();
    let expected = LfsPointer {
        oid: [8; 32],
        size: 9,
        extensions: Vec::new(),
    }
    .serialize();

    assert_eq!(
        pointer_compare(&generated, &expected).unwrap(),
        std::process::ExitCode::from(1)
    );
}

#[test]
fn effective_strict_rejects_conflicting_flags() {
    assert!(effective_strict(true, true, true).is_err());
}

#[test]
fn effective_strict_accepts_no_strict_check_mode() {
    assert!(!effective_strict(true, false, true).unwrap());
}

#[test]
fn pointer_check_strict_rejects_noncanonical_pointer() {
    let mut pointer = LfsPointer {
        oid: [7; 32],
        size: 9,
        extensions: Vec::new(),
    }
    .serialize();
    pointer.pop();

    assert_eq!(
        pointer_check_bytes(&pointer, true).unwrap(),
        std::process::ExitCode::from(2)
    );
    assert_eq!(
        pointer_check_bytes(&pointer, false).unwrap(),
        std::process::ExitCode::SUCCESS
    );
}
