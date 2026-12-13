use super::*;
use crate::stage::{OutKind, StageName};
use std::path::PathBuf;

fn make_stage() -> Stage {
    Stage::new(
        StageName::parse("train").unwrap(),
        Cmd::Shell("python train.py".into()),
    )
}

fn resolved(
    cmd: Cmd,
    deps: BTreeMap<String, [u8; 32]>,
    params: BTreeMap<String, String>,
    env: EnvSpec,
    outs: Vec<Out>,
) -> ResolvedStage {
    ResolvedStage {
        stage: make_stage(),
        dep_hashes: deps,
        params,
        env,
        cmd,
        outs,
    }
}

fn hash_of(r: &ResolvedStage) -> StageHash {
    compute(r)
}

fn hash_of_with_policy_version(r: &ResolvedStage, version: u16) -> StageHash {
    compute_with_policy_version(r, version)
}

#[test]
fn hex_is_64_lowercase_chars() {
    let h = StageHash([0xab; 32]);
    let hex = h.as_hex();
    assert_eq!(hex.len(), 64);
    assert!(
        hex.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    );
    assert_eq!(&hex[..4], "abab");
}

#[test]
fn argv_and_shell_with_same_tokens_hash_differently() {
    // R1: Cmd::Argv(["python", "train.py"]) and
    // Cmd::Shell("python train.py") must NOT collide.
    let argv = resolved(
        Cmd::Argv(vec!["python".into(), "train.py".into()]),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![],
    );
    let shell = resolved(
        Cmd::Shell("python train.py".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![],
    );
    assert_ne!(hash_of(&argv), hash_of(&shell));
}

#[test]
fn shell_list_and_joined_shell_hash_differently() {
    let shell_list = resolved(
        Cmd::ShellList(vec!["cd subdir".into(), "pwd".into()]),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![],
    );
    let joined = resolved(
        Cmd::Shell("cd subdir && pwd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![],
    );
    assert_ne!(hash_of(&shell_list), hash_of(&joined));
}

#[test]
fn dep_order_does_not_affect_hash() {
    let mut deps_a = BTreeMap::new();
    deps_a.insert("a.txt".into(), [1; 32]);
    deps_a.insert("b.txt".into(), [2; 32]);

    // BTreeMap is always sorted, but the test documents the
    // invariant: insertion order is irrelevant.
    let mut deps_b = BTreeMap::new();
    deps_b.insert("b.txt".into(), [2; 32]);
    deps_b.insert("a.txt".into(), [1; 32]);

    let r_a = resolved(
        Cmd::Shell("cmd".into()),
        deps_a,
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![],
    );
    let r_b = resolved(
        Cmd::Shell("cmd".into()),
        deps_b,
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![],
    );
    assert_eq!(hash_of(&r_a), hash_of(&r_b));
}

#[test]
fn param_order_does_not_affect_hash() {
    let mut params_a = BTreeMap::new();
    params_a.insert("lr".into(), "0.01".into());
    params_a.insert("epochs".into(), "5".into());

    let mut params_b = BTreeMap::new();
    params_b.insert("epochs".into(), "5".into());
    params_b.insert("lr".into(), "0.01".into());

    let r_a = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        params_a,
        EnvSpec::Empty,
        vec![],
    );
    let r_b = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        params_b,
        EnvSpec::Empty,
        vec![],
    );
    assert_eq!(hash_of(&r_a), hash_of(&r_b));
}

#[test]
fn env_allowlist_order_does_not_affect_hash() {
    let r_a = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Allowlist(vec!["A".into(), "B".into(), "C".into()]),
        vec![],
    );
    let r_b = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Allowlist(vec!["C".into(), "A".into(), "B".into()]),
        vec![],
    );
    assert_eq!(hash_of(&r_a), hash_of(&r_b));
}

#[test]
fn env_policy_changes_affect_hash() {
    let inherit = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Inherit,
        vec![],
    );
    let empty = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![],
    );
    let allow = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Allowlist(vec!["A".into()]),
        vec![],
    );
    assert_ne!(hash_of(&inherit), hash_of(&empty));
    assert_ne!(hash_of(&inherit), hash_of(&allow));
    assert_ne!(hash_of(&empty), hash_of(&allow));
}

#[test]
fn out_order_does_not_affect_hash() {
    let out_a = Out::new(PathBuf::from("a.txt"), OutKind::File);
    let out_b = Out::new(PathBuf::from("b.txt"), OutKind::File);

    let r_a = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![out_a.clone(), out_b.clone()],
    );
    let r_b = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![out_b, out_a],
    );
    assert_eq!(hash_of(&r_a), hash_of(&r_b));
}

#[test]
fn output_remote_name_does_not_affect_hash() {
    let mut remote = Out::new(PathBuf::from("model.pkl"), OutKind::File);
    remote.remote = Some("cold-storage".to_owned());
    let plain = Out::new(PathBuf::from("model.pkl"), OutKind::File);

    let r_remote = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![remote],
    );
    let r_plain = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![plain],
    );
    assert_eq!(hash_of(&r_remote), hash_of(&r_plain));
}

#[test]
fn file_vs_directory_out_affects_hash() {
    let file = Out::new(PathBuf::from("out"), OutKind::File);
    let dir = Out::new(PathBuf::from("out"), OutKind::Directory);
    let r_file = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![file],
    );
    let r_dir = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![dir],
    );
    assert_ne!(hash_of(&r_file), hash_of(&r_dir));
}

#[test]
fn out_cache_policy_affects_hash() {
    let cached = Out::new(PathBuf::from("out"), OutKind::File);
    let mut uncached = cached.clone();
    uncached.cache = false;
    let r_cached = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![cached],
    );
    let r_uncached = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![uncached],
    );
    assert_ne!(hash_of(&r_cached), hash_of(&r_uncached));
}

#[test]
fn out_push_policy_affects_hash() {
    let pushable = Out::new(PathBuf::from("out"), OutKind::File);
    let mut local_only = pushable.clone();
    local_only.push = false;
    let r_pushable = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![pushable],
    );
    let r_local_only = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![local_only],
    );
    assert_ne!(hash_of(&r_pushable), hash_of(&r_local_only));
}

#[test]
fn different_commands_hash_differently() {
    let r_a = resolved(
        Cmd::Shell("a".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![],
    );
    let r_b = resolved(
        Cmd::Shell("b".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![],
    );
    assert_ne!(hash_of(&r_a), hash_of(&r_b));
}

/// Helper: build a resolved stage with the given flags, otherwise
/// identical. Keeps the flag-sensitivity tests free of boilerplate.
fn resolved_with_flags(nondeterministic: bool, hermetic: bool) -> ResolvedStage {
    let mut stage = make_stage();
    stage.nondeterministic = nondeterministic;
    stage.hermetic = hermetic;
    ResolvedStage {
        stage,
        dep_hashes: BTreeMap::new(),
        params: BTreeMap::new(),
        env: EnvSpec::Empty,
        cmd: Cmd::Shell("cmd".into()),
        outs: vec![],
    }
}

#[test]
fn hermetic_flag_participates_in_hash() {
    let off = resolved_with_flags(false, false);
    let on = resolved_with_flags(false, true);
    assert_ne!(hash_of(&off), hash_of(&on));
}

#[test]
fn hermetic_policy_version_participates_in_hash() {
    let hermetic = resolved_with_flags(false, true);
    assert_ne!(
        hash_of_with_policy_version(&hermetic, 1),
        hash_of_with_policy_version(&hermetic, 2)
    );

    let non_hermetic = resolved_with_flags(false, false);
    assert_eq!(
        hash_of_with_policy_version(&non_hermetic, 1),
        hash_of_with_policy_version(&non_hermetic, 2)
    );
}

#[test]
fn nondeterministic_flag_participates_in_hash() {
    let off = resolved_with_flags(false, false);
    let on = resolved_with_flags(true, false);
    assert_ne!(hash_of(&off), hash_of(&on));
}

#[test]
fn flag_combinations_all_distinct() {
    let ff = hash_of(&resolved_with_flags(false, false));
    let ft = hash_of(&resolved_with_flags(false, true));
    let tf = hash_of(&resolved_with_flags(true, false));
    let tt = hash_of(&resolved_with_flags(true, true));
    // Four flag combinations must map to four distinct hashes —
    // otherwise a user flipping hermetic or nondeterministic could
    // silently collide with a cached entry.
    let hashes = [ff, ft, tf, tt];
    for i in 0..hashes.len() {
        for j in (i + 1)..hashes.len() {
            assert_ne!(hashes[i], hashes[j], "flag combo collision i={i} j={j}");
        }
    }
}

#[test]
fn default_flags_unchanged_hash() {
    // Belt-and-suspenders: the default `Stage::new` leaves both
    // flags at `false`, which is what the hasher used to hard-code.
    // If this test drifts, every existing cache entry will miss.
    let default = resolved_with_flags(false, false);
    let control = resolved(
        Cmd::Shell("cmd".into()),
        BTreeMap::new(),
        BTreeMap::new(),
        EnvSpec::Empty,
        vec![],
    );
    assert_eq!(hash_of(&default), hash_of(&control));
}

#[test]
fn hash_is_deterministic() {
    let r = resolved(
        Cmd::Argv(vec!["cp".into(), "a".into(), "b".into()]),
        {
            let mut m = BTreeMap::new();
            m.insert("a".into(), [7; 32]);
            m
        },
        {
            let mut m = BTreeMap::new();
            m.insert("k".into(), "v".into());
            m
        },
        EnvSpec::Allowlist(vec!["PATH".into()]),
        vec![Out::new(PathBuf::from("b"), OutKind::File)],
    );
    assert_eq!(hash_of(&r), hash_of(&r));
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(16))]

    /// Property: flipping `hermetic` while holding everything else
    /// constant always produces a distinct stage hash. A collision
    /// here would let a cached non-hermetic result satisfy a
    /// hermetic-declared stage, defeating the sandbox guarantee.
    #[test]
    fn prop_hermetic_flag_changes_hash(nondet: bool, cmd_is_argv: bool) {
        let cmd = if cmd_is_argv {
            Cmd::Argv(vec!["cmd".into()])
        } else {
            Cmd::Shell("cmd".into())
        };
        let mut stage_off = make_stage();
        stage_off.nondeterministic = nondet;
        stage_off.hermetic = false;
        let mut stage_on = stage_off.clone();
        stage_on.hermetic = true;

        let off = ResolvedStage {
            stage: stage_off,
            dep_hashes: BTreeMap::new(),
            params: BTreeMap::new(),
            env: EnvSpec::Empty,
            cmd: cmd.clone(),
            outs: vec![],
        };
        let on = ResolvedStage {
            stage: stage_on,
            dep_hashes: BTreeMap::new(),
            params: BTreeMap::new(),
            env: EnvSpec::Empty,
            cmd,
            outs: vec![],
        };
        proptest::prop_assert_ne!(compute(&off), compute(&on));
    }

    /// Property: flipping `nondeterministic` with everything else
    /// constant always changes the stage hash. Guards against the
    /// `ResolvedStage` codepath forgetting to feed the flag back
    /// into the blake3 input.
    #[test]
    fn prop_nondeterministic_flag_changes_hash(herm: bool, cmd_is_argv: bool) {
        let cmd = if cmd_is_argv {
            Cmd::Argv(vec!["cmd".into()])
        } else {
            Cmd::Shell("cmd".into())
        };
        let mut stage_off = make_stage();
        stage_off.hermetic = herm;
        stage_off.nondeterministic = false;
        let mut stage_on = stage_off.clone();
        stage_on.nondeterministic = true;

        let off = ResolvedStage {
            stage: stage_off,
            dep_hashes: BTreeMap::new(),
            params: BTreeMap::new(),
            env: EnvSpec::Empty,
            cmd: cmd.clone(),
            outs: vec![],
        };
        let on = ResolvedStage {
            stage: stage_on,
            dep_hashes: BTreeMap::new(),
            params: BTreeMap::new(),
            env: EnvSpec::Empty,
            cmd,
            outs: vec![],
        };
        proptest::prop_assert_ne!(compute(&off), compute(&on));
    }
}

// --- Directory tree hasher tests ------------------------------

use tempfile::TempDir;

fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(full, bytes).unwrap();
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn empty_directory_hashes_to_stable_value() {
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    let ha = hash_directory(a.path(), false).unwrap();
    let hb = hash_directory(b.path(), false).unwrap();
    assert_eq!(ha.hash, hb.hash);
    assert!(ha.manifest.is_empty());
}

#[test]
fn non_directory_root_is_rejected() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("f");
    std::fs::write(&file, b"hello").unwrap();
    let err = hash_directory(&file, false).unwrap_err();
    assert!(matches!(err, CrabError::Io(_)));
}

#[test]
fn hash_is_stable_across_repeated_runs() {
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "a.txt", b"hello");
    write_file(tmp.path(), "sub/b.txt", b"world");

    let h1 = hash_directory(tmp.path(), false).unwrap();
    let h2 = hash_directory(tmp.path(), false).unwrap();
    assert_eq!(h1.hash, h2.hash);
    assert_eq!(h1.manifest, h2.manifest);
}

#[test]
fn changing_file_content_changes_hash() {
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "a.txt", b"before");
    let first = hash_directory(tmp.path(), false).unwrap().hash;

    write_file(tmp.path(), "a.txt", b"after");
    let second = hash_directory(tmp.path(), false).unwrap().hash;

    assert_ne!(first, second);
}

#[test]
fn nested_dirs_produce_sorted_deterministic_manifest() {
    let tmp = TempDir::new().unwrap();
    // Create files in declared-order chaos so any reliance on
    // enumeration order shows up as a diff against the sorted
    // expectation.
    write_file(tmp.path(), "zeta/c.txt", b"3");
    write_file(tmp.path(), "alpha/a.txt", b"1");
    write_file(tmp.path(), "alpha/b.txt", b"2");

    let result = hash_directory(tmp.path(), false).unwrap();

    let paths: Vec<String> = result
        .manifest
        .iter()
        .map(|e| path_to_nfc_string(&e.path))
        .collect();
    let mut expected = paths.clone();
    expected.sort();
    assert_eq!(paths, expected);

    let dirs: Vec<_> = result
        .manifest
        .iter()
        .filter(|e| e.kind == TreeEntryKind::Directory)
        .map(|e| path_to_nfc_string(&e.path))
        .collect();
    assert!(dirs.contains(&"alpha".to_owned()));
    assert!(dirs.contains(&"zeta".to_owned()));
}

#[cfg(unix)]
#[test]
fn symlink_inside_directory_is_rejected() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "real.txt", b"x");
    symlink(tmp.path().join("real.txt"), tmp.path().join("link.txt")).unwrap();

    let err = hash_directory(tmp.path(), false).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("symlink"), "unexpected error: {msg}");
}

#[test]
fn gitignore_excludes_matched_file() {
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "keep.txt", b"keep");
    write_file(tmp.path(), "ignored.log", b"drop");
    write_file(tmp.path(), ".gitignore", b"*.log\n");

    let with_ignore = hash_directory(tmp.path(), true).unwrap();
    let names: Vec<String> = with_ignore
        .manifest
        .iter()
        .map(|e| path_to_nfc_string(&e.path))
        .collect();
    assert!(names.iter().any(|n| n == "keep.txt"));
    assert!(
        !names.iter().any(|n| n == "ignored.log"),
        "ignored.log should be excluded, manifest: {names:?}"
    );

    let no_ignore = hash_directory(tmp.path(), false).unwrap();
    assert_ne!(no_ignore.hash, with_ignore.hash);
}

#[test]
fn sidecar_tmp_files_are_excluded() {
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "out.txt", b"final");
    write_file(tmp.path(), "out.txt.crab.tmp.abc123", b"partial");

    let result = hash_directory(tmp.path(), false).unwrap();
    let names: Vec<String> = result
        .manifest
        .iter()
        .map(|e| path_to_nfc_string(&e.path))
        .collect();
    assert!(names.iter().any(|n| n == "out.txt"));
    assert!(
        !names.iter().any(|n| n.contains(".crab.tmp.")),
        "sidecar must be excluded: {names:?}"
    );
}

#[test]
fn dotgit_and_dotcrab_are_excluded() {
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), ".git/HEAD", b"ref");
    write_file(tmp.path(), ".crab/staging/x", b"stage");
    write_file(tmp.path(), "visible.txt", b"ok");

    let result = hash_directory(tmp.path(), false).unwrap();
    let names: Vec<String> = result
        .manifest
        .iter()
        .map(|e| path_to_nfc_string(&e.path))
        .collect();
    assert!(names.iter().any(|n| n == "visible.txt"));
    assert!(!names.iter().any(|n| n.starts_with(".git")));
    assert!(!names.iter().any(|n| n.starts_with(".crab")));
}

#[cfg(unix)]
#[test]
fn different_file_modes_produce_different_hashes() {
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    write_file(a.path(), "x.sh", b"#!/bin/sh\n");
    write_file(b.path(), "x.sh", b"#!/bin/sh\n");
    set_mode(&a.path().join("x.sh"), 0o644);
    set_mode(&b.path().join("x.sh"), 0o755);

    let ha = hash_directory(a.path(), false).unwrap();
    let hb = hash_directory(b.path(), false).unwrap();
    assert_ne!(ha.hash, hb.hash);
}

#[test]
fn nfc_and_nfd_filenames_hash_identically() {
    // "café" — composed (NFC) vs decomposed (NFD). The manifest's
    // NFC normalization should canonicalize both forms before
    // hashing, so the two temp dirs produce the same digest even
    // when one filesystem stores NFC and another stores NFD.
    let nfc_name = "caf\u{00e9}.txt";
    let nfd_name = "cafe\u{0301}.txt";

    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    write_file(a.path(), nfc_name, b"content");
    write_file(b.path(), nfd_name, b"content");

    let ha = hash_directory(a.path(), false).unwrap();
    let hb = hash_directory(b.path(), false).unwrap();
    assert_eq!(ha.hash, hb.hash);
}

#[test]
fn empty_subdirectory_is_preserved() {
    let tmp = TempDir::new().unwrap();
    std::fs::create_dir_all(tmp.path().join("emptydir")).unwrap();
    let result = hash_directory(tmp.path(), false).unwrap();
    assert_eq!(result.manifest.len(), 1);
    assert_eq!(result.manifest[0].kind, TreeEntryKind::Directory);
    assert_eq!(
        path_to_nfc_string(&result.manifest[0].path),
        "emptydir".to_owned()
    );
}

#[test]
fn gitignore_negation_reincludes_matched_file() {
    let tmp = TempDir::new().unwrap();
    write_file(tmp.path(), "data/keep.log", b"keep");
    write_file(tmp.path(), "data/drop.log", b"drop");
    write_file(tmp.path(), ".gitignore", b"*.log\n!keep.log\n");

    let result = hash_directory(tmp.path(), true).unwrap();
    let names: Vec<String> = result
        .manifest
        .iter()
        .map(|e| path_to_nfc_string(&e.path))
        .collect();
    assert!(names.iter().any(|n| n.ends_with("keep.log")));
    assert!(!names.iter().any(|n| n.ends_with("drop.log")));
}
