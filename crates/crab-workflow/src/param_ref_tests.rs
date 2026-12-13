use super::*;

#[test]
fn bare_ref_uses_key_only() {
    let param = ParamRef::parse("model.lr").unwrap();
    assert_eq!(param.as_str(), "model.lr");
    assert_eq!(param.file(), None);
    assert_eq!(param.key(), Some("model.lr"));
    assert_eq!(param.lock_key_for("model.lr"), "model.lr");
}

#[test]
fn file_scoped_ref_formats_lock_key() {
    let param = ParamRef::parse_in_file(PathBuf::from("custom.yaml"), "epochs").unwrap();
    assert_eq!(param.file(), Some(Path::new("custom.yaml")));
    assert_eq!(param.key(), Some("epochs"));
    assert_eq!(param.to_string(), "custom.yaml:epochs");
    assert_eq!(param.lock_key_for("epochs"), "custom.yaml:epochs");
}

#[test]
fn all_in_file_tracks_every_scalar() {
    let param = ParamRef::all_in_file(PathBuf::from("params.json")).unwrap();
    assert!(param.tracks_all());
    assert_eq!(param.key(), None);
    assert_eq!(param.to_string(), "params.json:*");
}

#[test]
fn param_ref_rejects_empty_key() {
    let err = ParamRef::parse("").unwrap_err();
    assert!(matches!(err, WorkflowError::ParamRefInvalid { .. }));
}

#[test]
fn file_scoped_ref_rejects_empty_key() {
    let err = ParamRef::parse_in_file(PathBuf::from("custom.yaml"), "").unwrap_err();
    assert!(matches!(err, WorkflowError::ParamRefInvalid { .. }));
}

#[test]
fn param_file_rejects_absolute_or_parent_paths() {
    let absolute =
        ParamRef::all_in_file(std::env::temp_dir().join("crab-workflow-params.yaml")).unwrap_err();
    assert!(matches!(absolute, WorkflowError::ParamRefInvalid { .. }));

    let parent = ParamRef::all_in_file(PathBuf::from("../params.yaml")).unwrap_err();
    assert!(matches!(parent, WorkflowError::ParamRefInvalid { .. }));
}
