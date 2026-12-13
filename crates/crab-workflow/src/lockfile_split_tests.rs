use super::*;

use tempfile::TempDir;

fn workflow_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

#[test]
fn lockfile_path_for_maps_root_yaml_to_root_lock() {
    let p = Path::new("/repo/crab.yaml");
    assert_eq!(lockfile_path_for(p), PathBuf::from("/repo/crab.lock"));
}

#[test]
fn lockfile_path_for_maps_named_workflow_to_workflow_lock() {
    let p = Path::new("/repo/train.workflow.yaml");
    assert_eq!(
        lockfile_path_for(p),
        PathBuf::from("/repo/train.workflow.lock"),
    );
}

#[test]
fn lockfile_path_for_maps_nested_workflow_alongside_yaml() {
    let p = Path::new("/repo/pipelines/eval.workflow.yaml");
    assert_eq!(
        lockfile_path_for(p),
        PathBuf::from("/repo/pipelines/eval.workflow.lock"),
    );
}

#[test]
fn lockfile_path_for_falls_back_for_unusual_names() {
    let p = Path::new("/repo/custom.yaml");
    assert_eq!(lockfile_path_for(p), PathBuf::from("/repo/custom.lock"));
}

#[test]
fn single_mode_ignores_workflow_files_and_reads_root_lock() {
    let tmp = TempDir::new().unwrap();
    // No lockfile on disk — Single mode returns a default.
    let wfs: Vec<PathBuf> = vec![];
    let merged = load_lockfiles(tmp.path(), &wfs, LockfileMode::Single).unwrap();
    assert!(merged.stages.is_empty());
}

#[test]
fn split_mode_returns_empty_when_no_workflow_files() {
    let tmp = TempDir::new().unwrap();
    let merged = load_lockfiles(tmp.path(), &[], LockfileMode::Split).unwrap();
    assert!(merged.stages.is_empty());
}

#[test]
fn partition_sends_stages_to_their_declared_yaml() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let train_yaml = workflow_path(root, "train.workflow.yaml");
    let eval_yaml = workflow_path(root, "eval.workflow.yaml");

    let mut lockfile = Lockfile::new();
    // Stages are empty on purpose — we're only checking the
    // partitioning, not the stage bytes themselves.
    let preprocess = StageName::parse("preprocess").unwrap();
    let train = StageName::parse("train").unwrap();
    let evaluate = StageName::parse("evaluate").unwrap();

    // Synthesize minimal LockedStage entries via the default
    // Lockfile path — borrow an empty one and clone stubs into
    // place. Here we just prove bucketing; concrete fields are
    // exercised by the main lockfile tests.
    let stub = crate::LockedStage {
        stage_hash: crab_types::workflow::StageHash([0u8; 32]),
        cmd: crate::cache::CachedCmd::Shell {
            shell: "echo".into(),
        },
        deps: vec![],
        params: BTreeMap::new(),
        env: BTreeMap::new(),
        outs: vec![],
        metrics: vec![],
        plots: vec![],
        executed_at: String::new(),
        duration_ms: 0,
        host_fingerprint: String::new(),
        attempts: 1,
        source: "Local".into(),
    };
    lockfile.stages.insert(preprocess.clone(), stub.clone());
    lockfile.stages.insert(train.clone(), stub.clone());
    lockfile.stages.insert(evaluate.clone(), stub.clone());

    let mut provenance: StageProvenance = BTreeMap::new();
    provenance.insert(preprocess.clone(), train_yaml.clone());
    provenance.insert(train.clone(), train_yaml.clone());
    provenance.insert(evaluate.clone(), eval_yaml.clone());

    let workflow_files = vec![train_yaml.clone(), eval_yaml.clone()];
    let buckets = partition_stages(root, &workflow_files, &provenance, &lockfile);

    let train_lock = buckets
        .iter()
        .find(|(p, _)| p == &lockfile_path_for(&train_yaml))
        .expect("train bucket");
    let eval_lock = buckets
        .iter()
        .find(|(p, _)| p == &lockfile_path_for(&eval_yaml))
        .expect("eval bucket");

    assert_eq!(train_lock.1.stages.len(), 2);
    assert!(train_lock.1.stages.contains_key(&preprocess));
    assert!(train_lock.1.stages.contains_key(&train));

    assert_eq!(eval_lock.1.stages.len(), 1);
    assert!(eval_lock.1.stages.contains_key(&evaluate));
}

#[test]
fn stages_without_provenance_land_in_root_bucket() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let root_yaml = workflow_path(root, "crab.yaml");
    let train_yaml = workflow_path(root, "train.workflow.yaml");

    let mut lockfile = Lockfile::new();
    let orphan = StageName::parse("setup").unwrap();
    let stub = crate::LockedStage {
        stage_hash: crab_types::workflow::StageHash([0u8; 32]),
        cmd: crate::cache::CachedCmd::Shell {
            shell: "echo".into(),
        },
        deps: vec![],
        params: BTreeMap::new(),
        env: BTreeMap::new(),
        outs: vec![],
        metrics: vec![],
        plots: vec![],
        executed_at: String::new(),
        duration_ms: 0,
        host_fingerprint: String::new(),
        attempts: 1,
        source: "Local".into(),
    };
    lockfile.stages.insert(orphan.clone(), stub);

    let provenance: StageProvenance = BTreeMap::new();
    let workflow_files = vec![train_yaml.clone()];
    let buckets = partition_stages(root, &workflow_files, &provenance, &lockfile);

    let root_lock_path = lockfile_path_for(&root_yaml);
    let root_bucket = buckets
        .iter()
        .find(|(p, _)| p == &root_lock_path)
        .expect("root bucket");
    assert!(root_bucket.1.stages.contains_key(&orphan));
}
