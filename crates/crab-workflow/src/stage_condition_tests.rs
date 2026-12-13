use super::*;

#[test]
fn condition_expr_evaluates_equality() {
    assert!(StageCondition::Expr("'prod' == \"prod\"".to_owned()).evaluate(Path::new(".")));
    assert!(!StageCondition::Expr("prod == dev".to_owned()).evaluate(Path::new(".")));
}

#[test]
fn condition_expr_evaluates_inequality() {
    assert!(StageCondition::Expr("prod != dev".to_owned()).evaluate(Path::new(".")));
    assert!(!StageCondition::Expr("'prod' != \"prod\"".to_owned()).evaluate(Path::new(".")));
}

#[test]
fn condition_expr_treats_unknown_non_empty_expression_as_truthy() {
    assert!(StageCondition::Expr("ready".to_owned()).evaluate(Path::new(".")));
    assert!(!StageCondition::Expr("   ".to_owned()).evaluate(Path::new(".")));
}

#[test]
fn condition_file_exists_resolves_relative_to_repo_root() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("flag"), b"ok").unwrap();

    assert!(
        StageCondition::FileExists(PathBuf::from("flag")).evaluate(tmp.path()),
        "relative file condition should resolve inside repo root"
    );
    assert!(!StageCondition::FileExists(PathBuf::from("missing")).evaluate(tmp.path()));
}

#[test]
fn condition_env_is_false_for_missing_variable() {
    let name = "CRAB_WORKFLOW_CONDITION_TEST_VARIABLE_SHOULD_NOT_EXIST";
    assert!(!StageCondition::Env(name.to_owned()).evaluate(Path::new(".")));
}
