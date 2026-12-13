use super::*;

#[test]
fn out_validate_rejects_absolute_paths() {
    let stage = StageName::parse("train").unwrap();
    let out = Out::new(PathBuf::from("/etc/passwd"), OutKind::File);
    let err = out.validate(&stage).unwrap_err();
    assert!(
        matches!(err, WorkflowError::StageOutMalformed { reason, .. } if reason.contains("cache: false"))
    );
}

#[test]
fn out_validate_accepts_uncached_absolute_external_output() {
    let stage = StageName::parse("train").unwrap();
    let mut out = Out::new(PathBuf::from("/tmp/crab-external-output"), OutKind::File);
    out.cache = false;
    out.push = false;
    out.validate(&stage)
        .expect("uncached absolute external output should validate");
}

#[test]
fn out_validate_rejects_cached_external_url_output() {
    let stage = StageName::parse("train").unwrap();
    let out = Out::new(PathBuf::from("s3://bucket/model.pkl"), OutKind::File);
    let err = out.validate(&stage).unwrap_err();
    assert!(
        matches!(err, WorkflowError::StageOutMalformed { reason, .. } if reason.contains("cache: false"))
    );
}

#[test]
fn out_validate_rejects_stdout_external_url_output() {
    let stage = StageName::parse("train").unwrap();
    let mut out = Out::new(
        PathBuf::from("https://example.com/model.pkl"),
        OutKind::Stdout,
    );
    out.cache = false;
    out.push = false;
    let err = out.validate(&stage).unwrap_err();
    assert!(
        matches!(err, WorkflowError::StageOutMalformed { reason, .. } if reason.contains("stdout"))
    );
}

#[test]
fn out_validate_rejects_double_dot_components() {
    let stage = StageName::parse("train").unwrap();
    let out = Out::new(PathBuf::from("outs/../escape"), OutKind::File);
    let err = out.validate(&stage).unwrap_err();
    assert!(
        matches!(err, WorkflowError::StageOutMalformed { reason, .. } if reason.contains(".."))
    );
}

#[test]
fn out_validate_accepts_relative_paths() {
    let stage = StageName::parse("train").unwrap();
    let out = Out::new(PathBuf::from("outs/model.pkl"), OutKind::File);
    out.validate(&stage).expect("relative path should validate");
}

#[test]
fn wdir_validate_accepts_relative_paths() {
    let stage = StageName::parse("train").unwrap();
    validate_wdir(Path::new("training"), &stage).expect("relative path should validate");
    validate_wdir(Path::new("sub/dir"), &stage).expect("nested relative path should validate");
}

#[test]
fn wdir_validate_rejects_absolute_paths() {
    let stage = StageName::parse("train").unwrap();
    let err = validate_wdir(Path::new("/absolute/path"), &stage).unwrap_err();
    assert!(
        matches!(err, WorkflowError::WdirInvalid { reason, .. } if reason.contains("relative")),
        "wrong error: {err}"
    );
}

#[test]
fn wdir_validate_rejects_parent_traversal() {
    let stage = StageName::parse("train").unwrap();
    let err = validate_wdir(Path::new("sub/../escape"), &stage).unwrap_err();
    assert!(
        matches!(err, WorkflowError::WdirInvalid { reason, .. } if reason.contains("..")),
        "wrong error: {err}"
    );
}
