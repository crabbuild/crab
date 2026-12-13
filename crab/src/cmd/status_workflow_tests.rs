use super::*;
use crate::workflow::cache::{CachedCmd, CachedOut, StageCacheEntry};
use crate::workflow::stage::{Cmd, EnvSpec, ParamRef, Stage, StageName};
use crab_workflow::LockedDep;
use std::collections::BTreeMap;
use std::fs;
use tempfile::TempDir;

fn write_yaml(root: &Path, body: &str) {
    fs::write(root.join("crab.yaml"), body).unwrap();
}

/// Compute a stage hash and populate a cache entry matching it
/// so [`Lockfile::upsert`] produces a lockfile row the status
/// command recognizes as up-to-date.
fn seed_lockfile(lockfile: &mut Lockfile, stage: &Stage, dep_hash: [u8; 32], dep_path: &str) {
    let resolved = ResolvedStage {
        stage: stage.clone(),
        dep_hashes: {
            let mut m = BTreeMap::new();
            m.insert(dep_path.to_owned(), dep_hash);
            m
        },
        params: BTreeMap::new(),
        env: stage.env.clone(),
        cmd: stage.cmd.clone(),
        outs: stage.outs.clone(),
    };
    let stage_hash = compute_stage_hash(&resolved);

    let entry = StageCacheEntry {
        schema_version: 1,
        stage_hash,
        stage_name: stage.name.as_str().to_owned(),
        cmd: match &stage.cmd {
            Cmd::Argv(a) => CachedCmd::Argv { argv: a.clone() },
            Cmd::Shell(s) => CachedCmd::Shell { shell: s.clone() },
            Cmd::ShellList(commands) => CachedCmd::ShellList {
                commands: commands.clone(),
            },
        },
        outs: stage
            .outs
            .iter()
            .map(|o| CachedOut {
                path: o.path.clone(),
                kind: o.kind,
                push: o.push,
                remote: o.remote.clone(),
                file_hash: format!("b3:{}", hex_lower(&[0u8; 32])),
                size: 0,
                mode: 0o644,
                tree_manifest: None,
            })
            .collect(),
        metrics: Vec::new(),
        plots: Vec::new(),
        executed_at: "2024-01-01T00:00:00.000Z".into(),
        duration_ms: 1,
        exec_id: None,
        attempts: 1,
        host_fingerprint: "test-host".into(),
    };

    let locked_deps = vec![LockedDep {
        path: PathBuf::from(dep_path),
        hash: dep_hash,
        size: 0,
    }];
    lockfile
        .upsert(&entry, locked_deps, BTreeMap::new(), BTreeMap::new())
        .unwrap();
}

fn hash_file(path: &Path) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    let mut file = std::fs::File::open(path).unwrap();
    std::io::copy(&mut file, &mut hasher).unwrap();
    *hasher.finalize().as_bytes()
}

#[test]
fn args_accept_dvc_remote_status_spellings() {
    let args =
        StatusArgs::try_parse_from(["status", "--cloud", "--remote", "origin", "--json"]).unwrap();

    assert!(args.cloud);
    assert_eq!(args.remote.as_deref(), Some("origin"));
    assert!(args.json);
}

#[test]
fn stage_hash_from_hex_requires_full_hex_digest() {
    let valid = "01".repeat(32);
    assert_eq!(stage_hash_from_hex(&valid).unwrap().as_hex(), valid);
    assert!(stage_hash_from_hex("abcd").is_err());
    assert!(stage_hash_from_hex(&format!("{}zz", "01".repeat(31))).is_err());
}

#[test]
fn matching_lockfile_reports_up_to_date() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_yaml(
        root,
        "stages:\n  build:\n    cmd: \"cp a.txt b.txt\"\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n    env: empty\n",
    );
    fs::write(root.join("a.txt"), b"hello").unwrap();

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("build").unwrap())
        .unwrap()
        .clone();

    let dep_hash = hash_file(&root.join("a.txt"));
    let mut lockfile = Lockfile::new();
    seed_lockfile(&mut lockfile, &stage, dep_hash, "a.txt");

    let entries = build_status_entries(
        &workflow,
        &lockfile,
        &BTreeMap::new(),
        root,
        &BTreeMap::new(),
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].state, "up_to_date");
    assert!(entries[0].reason.is_none());
}

#[test]
fn pinned_url_dep_reports_up_to_date_when_digest_matches_lockfile() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let digest = format!("b3:{}", "34".repeat(32));
    write_yaml(
        root,
        &format!(
            "stages:\n  fetch:\n    cmd: \"python fetch.py\"\n    deps:\n      - url:\n          url: \"https://example.com/data.bin\"\n          digest: \"{digest}\"\n    outs:\n      - data.bin\n    env: empty\n",
        ),
    );

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("fetch").unwrap())
        .unwrap()
        .clone();

    let mut lockfile = Lockfile::new();
    seed_lockfile(
        &mut lockfile,
        &stage,
        [0x34; 32],
        "https://example.com/data.bin",
    );

    let entries = build_status_entries(
        &workflow,
        &lockfile,
        &BTreeMap::new(),
        root,
        &BTreeMap::new(),
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].state, "up_to_date");
    assert!(entries[0].reason.is_none());
}

#[test]
fn http_url_dep_reports_up_to_date_when_body_matches_lockfile() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let url = crate::workflow::stage::test_support::serve_http_body_n(b"status-url-body", 2);
    write_yaml(
        root,
        &format!(
            "stages:\n  fetch:\n    cmd: \"python fetch.py\"\n    deps:\n      - \"{url}\"\n    outs:\n      - data.bin\n    env: empty\n",
        ),
    );

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("fetch").unwrap())
        .unwrap()
        .clone();

    let mut lockfile = Lockfile::new();
    seed_lockfile(
        &mut lockfile,
        &stage,
        *blake3::hash(b"status-url-body").as_bytes(),
        &url,
    );

    let entries = build_status_entries(
        &workflow,
        &lockfile,
        &BTreeMap::new(),
        root,
        &BTreeMap::new(),
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].state, "up_to_date");
    assert!(entries[0].reason.is_none());
}

#[test]
fn remote_alias_url_dep_reports_up_to_date_when_body_matches_lockfile() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let base_url = crate::workflow::stage::test_support::serve_http_body_n(b"status-alias-body", 2);
    let base_url = base_url.trim_end_matches("data.bin").to_owned();
    write_yaml(
        root,
        "stages:\n  fetch:\n    cmd: \"python fetch.py\"\n    deps:\n      - \"remote://datasets/raw.csv\"\n    outs:\n      - data.bin\n    env: empty\n",
    );

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("fetch").unwrap())
        .unwrap()
        .clone();

    let mut lockfile = Lockfile::new();
    seed_lockfile(
        &mut lockfile,
        &stage,
        *blake3::hash(b"status-alias-body").as_bytes(),
        "remote://datasets/raw.csv",
    );
    let aliases = BTreeMap::from([("datasets".to_owned(), base_url)]);

    let entries = build_status_entries(&workflow, &lockfile, &BTreeMap::new(), root, &aliases);

    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].state, "up_to_date");
    assert!(entries[0].reason.is_none());
}

#[test]
fn http_url_dep_reports_stale_when_body_differs_from_lockfile() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let url = crate::workflow::stage::test_support::serve_http_body_n(b"new-url-body", 2);
    write_yaml(
        root,
        &format!(
            "stages:\n  fetch:\n    cmd: \"python fetch.py\"\n    deps:\n      - url:\n          url: \"{url}\"\n    outs:\n      - data.bin\n    env: empty\n",
        ),
    );

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("fetch").unwrap())
        .unwrap()
        .clone();

    let mut lockfile = Lockfile::new();
    seed_lockfile(
        &mut lockfile,
        &stage,
        *blake3::hash(b"old-url-body").as_bytes(),
        &url,
    );

    let entries = build_status_entries(
        &workflow,
        &lockfile,
        &BTreeMap::new(),
        root,
        &BTreeMap::new(),
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].state, "stale");
    assert_eq!(entries[0].reason.as_deref(), Some("dep"));
    assert_eq!(entries[0].changed_key.as_deref(), Some(url.as_str()));
}

#[test]
fn always_changed_stage_reports_stale_even_when_hash_matches() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_yaml(
        root,
        "stages:\n  poll:\n    cmd: \"cp a.txt b.txt\"\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n    env: empty\n    always_changed: true\n",
    );
    fs::write(root.join("a.txt"), b"hello").unwrap();

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("poll").unwrap())
        .unwrap()
        .clone();

    let dep_hash = hash_file(&root.join("a.txt"));
    let mut lockfile = Lockfile::new();
    seed_lockfile(&mut lockfile, &stage, dep_hash, "a.txt");

    let entries = build_status_entries(
        &workflow,
        &lockfile,
        &BTreeMap::new(),
        root,
        &BTreeMap::new(),
    );
    assert_eq!(entries[0].state, "stale");
    assert_eq!(entries[0].reason.as_deref(), Some("always_changed"));
    assert!(entries[0].stage_hash.is_some());
    assert!(entries[0].lockfile_stage_hash.is_some());
}

#[test]
fn changed_dep_reports_stale_dep() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_yaml(
        root,
        "stages:\n  build:\n    cmd: \"cp a.txt b.txt\"\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n    env: empty\n",
    );
    fs::write(root.join("a.txt"), b"original").unwrap();

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("build").unwrap())
        .unwrap()
        .clone();

    let orig_hash = hash_file(&root.join("a.txt"));
    let mut lockfile = Lockfile::new();
    seed_lockfile(&mut lockfile, &stage, orig_hash, "a.txt");

    // Mutate the dep after seeding — should now report stale-dep.
    fs::write(root.join("a.txt"), b"modified").unwrap();

    let entries = build_status_entries(
        &workflow,
        &lockfile,
        &BTreeMap::new(),
        root,
        &BTreeMap::new(),
    );
    assert_eq!(entries[0].state, "stale");
    assert_eq!(entries[0].reason.as_deref(), Some("dep"));
    assert_eq!(entries[0].changed_key.as_deref(), Some("a.txt"));
}

#[test]
fn missing_lockfile_reports_never_run() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_yaml(
        root,
        "stages:\n  build:\n    cmd: \"cp a.txt b.txt\"\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n    env: empty\n",
    );
    fs::write(root.join("a.txt"), b"hello").unwrap();

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let lockfile = Lockfile::new();

    let entries = build_status_entries(
        &workflow,
        &lockfile,
        &BTreeMap::new(),
        root,
        &BTreeMap::new(),
    );
    assert_eq!(entries[0].state, "never_run");
    assert!(entries[0].lockfile_stage_hash.is_none());
    assert!(entries[0].stage_hash.is_some());
}

#[test]
fn in_flight_stage_reports_in_flight() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_yaml(
        root,
        "stages:\n  build:\n    cmd: \"cp a.txt b.txt\"\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n    env: empty\n",
    );
    fs::write(root.join("a.txt"), b"hello").unwrap();

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let mut in_flight = BTreeMap::new();
    in_flight.insert(
        "build".to_owned(),
        "00000000-0000-0000-0000-000000000001".to_owned(),
    );

    let lockfile = Lockfile::new();
    let entries = build_status_entries(&workflow, &lockfile, &in_flight, root, &BTreeMap::new());
    assert_eq!(entries[0].state, "in_flight");
    assert_eq!(
        entries[0].run_id.as_deref(),
        Some("00000000-0000-0000-0000-000000000001")
    );
}

#[test]
fn stale_env_reports_env_category_on_policy_change() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_yaml(
        root,
        "stages:\n  build:\n    cmd: \"cp a.txt b.txt\"\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n    env:\n      - PATH\n",
    );
    fs::write(root.join("a.txt"), b"hello").unwrap();

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("build").unwrap())
        .unwrap()
        .clone();

    // Seed the lockfile using the same stage but with `env = empty`
    // so the recomputed hash differs by env policy alone.
    let mut alt = stage.clone();
    alt.env = EnvSpec::Empty;
    let dep_hash = hash_file(&root.join("a.txt"));
    let mut lockfile = Lockfile::new();
    seed_lockfile(&mut lockfile, &alt, dep_hash, "a.txt");

    let entries = build_status_entries(
        &workflow,
        &lockfile,
        &BTreeMap::new(),
        root,
        &BTreeMap::new(),
    );
    assert_eq!(entries[0].state, "stale");
    assert_eq!(entries[0].reason.as_deref(), Some("env"));
}

#[test]
fn stale_cmd_when_only_cmd_differs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_yaml(
        root,
        "stages:\n  build:\n    cmd: \"cp a.txt b.txt\"\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n    env: empty\n",
    );
    fs::write(root.join("a.txt"), b"hello").unwrap();

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("build").unwrap())
        .unwrap()
        .clone();

    // Seed the lockfile with a different cmd string, same deps.
    let mut alt = stage.clone();
    alt.cmd = Cmd::Shell("echo different".into());
    let dep_hash = hash_file(&root.join("a.txt"));
    let mut lockfile = Lockfile::new();
    seed_lockfile(&mut lockfile, &alt, dep_hash, "a.txt");

    let entries = build_status_entries(
        &workflow,
        &lockfile,
        &BTreeMap::new(),
        root,
        &BTreeMap::new(),
    );
    assert_eq!(entries[0].state, "stale");
    assert_eq!(entries[0].reason.as_deref(), Some("cmd"));
}

#[test]
fn why_payload_lists_diffs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_yaml(
        root,
        "stages:\n  build:\n    cmd: \"cp a.txt b.txt\"\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n    env: empty\n",
    );
    fs::write(root.join("a.txt"), b"new").unwrap();

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("build").unwrap())
        .unwrap()
        .clone();

    let old_hash = [7u8; 32];
    let mut lockfile = Lockfile::new();
    seed_lockfile(&mut lockfile, &stage, old_hash, "a.txt");

    let payload = build_why_payload(&stage, &[], &lockfile, root, &BTreeMap::new()).unwrap();
    assert!(!payload.up_to_date);
    assert!(
        payload
            .diffs
            .iter()
            .any(|d| d.category == "dep" && d.key == "a.txt")
    );
    assert!(payload.lockfile_stage_hash.is_some());
    assert_ne!(
        payload.stage_hash,
        payload.lockfile_stage_hash.as_deref().unwrap()
    );
}

#[test]
fn why_payload_marks_up_to_date_when_matching() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_yaml(
        root,
        "stages:\n  build:\n    cmd: \"cp a.txt b.txt\"\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n    env: empty\n",
    );
    fs::write(root.join("a.txt"), b"hello").unwrap();

    let workflow = discover::parse_all(root, &[root.join("crab.yaml")]).unwrap();
    let stage = workflow
        .stages
        .get(&StageName::parse("build").unwrap())
        .unwrap()
        .clone();

    let dep_hash = hash_file(&root.join("a.txt"));
    let mut lockfile = Lockfile::new();
    seed_lockfile(&mut lockfile, &stage, dep_hash, "a.txt");

    let payload = build_why_payload(&stage, &[], &lockfile, root, &BTreeMap::new()).unwrap();
    assert!(payload.up_to_date);
    assert!(payload.diffs.is_empty());
}

#[test]
fn first_map_diff_detects_added_key() {
    let mut a: BTreeMap<String, [u8; 32]> = BTreeMap::new();
    a.insert("x".into(), [0; 32]);
    let b: BTreeMap<String, [u8; 32]> = BTreeMap::new();
    assert_eq!(first_map_diff(&a, &b).as_deref(), Some("x"));
}

#[test]
fn first_map_diff_detects_removed_key() {
    let a: BTreeMap<String, [u8; 32]> = BTreeMap::new();
    let mut b: BTreeMap<String, [u8; 32]> = BTreeMap::new();
    b.insert("y".into(), [1; 32]);
    assert_eq!(first_map_diff(&a, &b).as_deref(), Some("y"));
}

#[test]
fn first_map_diff_detects_value_change() {
    let mut a: BTreeMap<String, [u8; 32]> = BTreeMap::new();
    a.insert("k".into(), [1; 32]);
    let mut b: BTreeMap<String, [u8; 32]> = BTreeMap::new();
    b.insert("k".into(), [2; 32]);
    assert_eq!(first_map_diff(&a, &b).as_deref(), Some("k"));
}

#[test]
fn first_map_diff_returns_none_when_equal() {
    let mut a: BTreeMap<String, [u8; 32]> = BTreeMap::new();
    a.insert("k".into(), [1; 32]);
    let b = a.clone();
    assert!(first_map_diff(&a, &b).is_none());
}

#[test]
fn param_ref_change_reports_param_category() {
    // Build two stages that differ only in params. The yaml
    // declares a param ref; the lockfile was seeded from a
    // version without it. With deps, cmd, env, and flags all
    // matching, classify_stale should settle on category=param.
    let mut stage_with = Stage::new(
        StageName::parse("build").unwrap(),
        Cmd::Shell("true".into()),
    );
    stage_with.env = EnvSpec::Empty;
    stage_with.params = vec![ParamRef::parse("model.lr").unwrap()];

    // Seed the lockfile by hand so the recorded deps are empty —
    // otherwise `seed_lockfile`'s phantom dep fires the dep
    // branch before the classifier ever reaches params.
    let mut stage_without = stage_with.clone();
    stage_without.params = vec![];
    let resolved = ResolvedStage {
        stage: stage_without.clone(),
        dep_hashes: BTreeMap::new(),
        params: BTreeMap::new(),
        env: stage_without.env.clone(),
        cmd: stage_without.cmd.clone(),
        outs: stage_without.outs.clone(),
    };
    let stage_hash = compute_stage_hash(&resolved);
    let entry = StageCacheEntry {
        schema_version: 1,
        stage_hash,
        stage_name: stage_without.name.as_str().to_owned(),
        cmd: CachedCmd::Shell {
            shell: "true".into(),
        },
        outs: Vec::new(),
        metrics: Vec::new(),
        plots: Vec::new(),
        executed_at: "2024-01-01T00:00:00.000Z".into(),
        duration_ms: 1,
        exec_id: None,
        attempts: 1,
        host_fingerprint: "test-host".into(),
    };
    let mut lockfile = Lockfile::new();
    lockfile
        .upsert(&entry, Vec::new(), BTreeMap::new(), BTreeMap::new())
        .unwrap();

    let locked = lockfile.get(&stage_with.name).unwrap();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("params.yaml"), b"model:\n  lr: 0.01\n").unwrap();
    let (reason, key) =
        classify_stale(&stage_with, &[], locked, tmp.path(), &BTreeMap::new(), None);
    assert_eq!(reason, "param");
    assert_eq!(key.as_deref(), Some("model.lr"));
}
