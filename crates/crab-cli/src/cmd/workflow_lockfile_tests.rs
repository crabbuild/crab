use super::*;
use std::fs;
use tempfile::TempDir;

fn base_args() -> ResolveArgs {
    ResolveArgs {
        ours: false,
        theirs: false,
        recompute: false,
        path: None,
        json: false,
    }
}

#[test]
fn default_strategy_is_recompute() {
    let args = base_args();
    assert_eq!(args.strategy(), ResolveStrategy::Recompute);
}

#[test]
fn explicit_flags_select_corresponding_strategy() {
    let mut a = base_args();
    a.ours = true;
    assert_eq!(a.strategy(), ResolveStrategy::Ours);
    let mut a = base_args();
    a.theirs = true;
    assert_eq!(a.strategy(), ResolveStrategy::Theirs);
    let mut a = base_args();
    a.recompute = true;
    assert_eq!(a.strategy(), ResolveStrategy::Recompute);
}

#[test]
fn resolve_in_writes_resolved_lockfile() {
    // Seed a conflicted lockfile on disk, invoke resolve_in, and
    // verify the file comes back clean and reloadable.
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("crab.lock");
    let conflicted = b"<<<<<<< HEAD\n\
        crab_hash_algo: \"crab.stage.v1\"\n\
        schema_version: 1\n\
        stages: {}\n\
        =======\n\
        crab_hash_algo: \"crab.stage.v1\"\n\
        schema_version: 1\n\
        stages: {}\n\
        >>>>>>> theirs\n";
    fs::write(&path, conflicted).unwrap();

    let mut args = base_args();
    args.path = Some(path.clone());
    resolve_in(&args, tmp.path()).unwrap();

    // Post-resolve, the file parses as a valid lockfile.
    let reloaded = Lockfile::load(&path).unwrap();
    assert_eq!(reloaded, Lockfile::default());
}

#[test]
fn resolve_in_reports_error_on_clean_file() {
    // Running resolve on a non-conflicted lockfile is a user
    // error — we surface the canonical merge-conflict variant
    // so the error-code system can map it consistently.
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("crab.lock");
    Lockfile::default().save(&path).unwrap();
    let mut args = base_args();
    args.path = Some(path);
    let err = resolve_in(&args, tmp.path()).expect_err("clean file must fail");
    assert!(matches!(err, CrabError::LockfileMergeConflict { .. }));
}

// ----- rewrite_config_for_split -----

#[test]
fn rewrite_config_empty_body_creates_workflow_section() {
    let out = rewrite_config_for_split("");
    assert_eq!(out, "[workflow]\nlockfile = \"split\"\n");
}

#[test]
fn rewrite_config_no_workflow_section_appends_one() {
    let input = "[storage]\ns3_bucket = \"my-bucket\"\n";
    let out = rewrite_config_for_split(input);
    assert!(out.contains("[storage]"));
    assert!(out.contains("[workflow]\nlockfile = \"split\""));
}

#[test]
fn rewrite_config_existing_workflow_without_lockfile_injects_key() {
    let input = "[workflow]\nenabled = true\n";
    let out = rewrite_config_for_split(input);
    // Injected as the first line inside the section — before
    // `enabled = true`. That keeps the `[workflow]` table
    // contiguous and doesn't create a duplicate header.
    let lockfile_pos = out.find("lockfile = \"split\"").unwrap();
    let enabled_pos = out.find("enabled = true").unwrap();
    assert!(
        lockfile_pos < enabled_pos,
        "key injected before existing entries"
    );
    // No duplicate headers introduced.
    assert_eq!(out.matches("[workflow]").count(), 1);
}

#[test]
fn rewrite_config_existing_lockfile_key_is_overwritten() {
    let input = "[workflow]\nlockfile = \"single\"\nenabled = true\n";
    let out = rewrite_config_for_split(input);
    assert!(out.contains("lockfile = \"split\""));
    assert!(!out.contains("lockfile = \"single\""));
    assert!(out.contains("enabled = true"));
}

#[test]
fn rewrite_config_preserves_existing_content() {
    let input = "# top-level comment\n[storage]\ns3_bucket = \"bucket\"\n\n\
                     [workflow]\nenabled = true\n";
    let out = rewrite_config_for_split(input);
    assert!(out.contains("# top-level comment"));
    assert!(out.contains("s3_bucket = \"bucket\""));
    assert!(out.contains("lockfile = \"split\""));
}

#[test]
fn rewrite_config_result_parses_as_valid_toml() {
    // The rewriter must produce TOML the parser accepts. Regression
    // guard for the earlier "append duplicate [workflow] header" bug
    // that produced unparseable output.
    let input = "[workflow]\nenabled = true\ndiscover = \"recursive\"\n";
    let out = rewrite_config_for_split(input);
    let parsed: toml::Value = toml::from_str(&out).expect("must be valid TOML");
    let wf = parsed
        .get("workflow")
        .and_then(|v| v.as_table())
        .expect("workflow table");
    assert_eq!(wf.get("lockfile").and_then(|v| v.as_str()), Some("split"));
    assert_eq!(wf.get("enabled").and_then(|v| v.as_bool()), Some(true));
}
