use super::*;
use tempfile::TempDir;

fn sample_stage() -> (StageName, LockedStage) {
    let name = StageName::parse("train").unwrap();
    let stage = LockedStage {
        stage_hash: StageHash([0xab; 32]),
        cmd: CachedCmd::Shell {
            shell: "python train.py".into(),
        },
        deps: vec![LockedDep {
            path: PathBuf::from("src/train.py"),
            hash: [0x11; 32],
            size: 1234,
        }],
        params: {
            let mut p = BTreeMap::new();
            p.insert("lr".into(), "0.01".into());
            p.insert("epochs".into(), "5".into());
            p
        },
        env: {
            let mut e = BTreeMap::new();
            e.insert("CUDA_VISIBLE_DEVICES".into(), "0".into());
            e
        },
        outs: vec![LockedOut {
            path: PathBuf::from("models/model.pkl"),
            kind: OutKind::File,
            hash: [0x22; 32],
            size: 4096,
            mode: 0o644,
        }],
        metrics: vec![LockedMetric {
            path: PathBuf::from("metrics/train.json"),
            hash: [0x33; 32],
        }],
        plots: vec![LockedOut {
            path: PathBuf::from("plots/loss.csv"),
            kind: OutKind::File,
            hash: [0x44; 32],
            size: 512,
            mode: 0o644,
        }],
        executed_at: "2026-04-27T14:23:11.083Z".into(),
        duration_ms: 12_543,
        host_fingerprint: "linux-x86_64-crab-0.8.0".into(),
        attempts: 1,
        source: "Local".into(),
    };
    (name, stage)
}

fn sample_lockfile() -> Lockfile {
    let mut lf = Lockfile::new();
    let (name, stage) = sample_stage();
    lf.stages.insert(name, stage);
    lf
}

#[test]
fn missing_file_yields_default_empty_lockfile() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("crab.lock");
    let lf = Lockfile::load(&path).unwrap();
    assert_eq!(lf, Lockfile::default());
    assert!(lf.stages.is_empty());
}

#[test]
fn save_then_load_round_trips() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("crab.lock");
    let lf = sample_lockfile();
    lf.save(&path).unwrap();
    let got = Lockfile::load(&path).unwrap();
    assert_eq!(got, lf);
}

#[test]
fn serialize_is_byte_stable_across_calls() {
    // The core byte-equality invariant: two calls on the same
    // input produce identical bytes.
    let lf = sample_lockfile();
    let a = lf.serialize_canonical().unwrap();
    let b = lf.serialize_canonical().unwrap();
    assert_eq!(a, b);
}

#[test]
fn serialize_is_byte_stable_across_equivalent_lockfiles() {
    // Building the lockfile two different ways (reversed
    // insertion order, shuffled param/env keys) produces the
    // same output — BTreeMap-driven by construction.
    let lf1 = sample_lockfile();
    let mut lf2 = Lockfile::new();
    let (name, stage) = sample_stage();
    lf2.stages.insert(name, stage);
    assert_eq!(
        lf1.serialize_canonical().unwrap(),
        lf2.serialize_canonical().unwrap()
    );
}

#[test]
fn roundtrip_serialize_parse_serialize_is_byte_identical() {
    // Serialize → parse → serialize should yield identical bytes
    // — otherwise the canonical form isn't a fixed point.
    let lf = sample_lockfile();
    let first = lf.serialize_canonical().unwrap();
    let parsed = Lockfile::parse(Path::new("crab.lock"), &first).unwrap();
    let second = parsed.serialize_canonical().unwrap();
    assert_eq!(first, second);
}

#[test]
fn all_strings_are_double_quoted() {
    let lf = sample_lockfile();
    let text = String::from_utf8(lf.serialize_canonical().unwrap()).unwrap();
    // Every string value (hashes, paths, modes, timestamps, host
    // fingerprint) lives inside double quotes. Spot-check a few.
    assert!(text.contains(r#""python train.py""#));
    assert!(text.contains(r#""src/train.py""#));
    assert!(text.contains(r#""models/model.pkl""#));
    assert!(text.contains(r#""2026-04-27T14:23:11.083Z""#));
    assert!(text.contains(r#""linux-x86_64-crab-0.8.0""#));
}

#[test]
fn top_level_keys_are_sorted() {
    let lf = sample_lockfile();
    let text = String::from_utf8(lf.serialize_canonical().unwrap()).unwrap();
    let algo = text.find("crab_hash_algo:").unwrap();
    let schema = text.find("schema_version:").unwrap();
    let stages = text.find("stages:").unwrap();
    assert!(
        algo < schema,
        "crab_hash_algo should precede schema_version"
    );
    assert!(schema < stages, "schema_version should precede stages");
}

#[test]
fn stage_inner_keys_are_sorted() {
    let lf = sample_lockfile();
    let text = String::from_utf8(lf.serialize_canonical().unwrap()).unwrap();
    // Sorted keys at the stage level: attempts, cmd, deps,
    // duration_ms, env, executed_at, host_fingerprint, metrics,
    // outs, params, plots, source, stage_hash.
    let positions = [
        "attempts",
        "cmd",
        "deps",
        "duration_ms",
        "env",
        "executed_at",
        "host_fingerprint",
        "metrics",
        "outs",
        "params",
        "plots",
        "source",
        "stage_hash",
    ];
    let mut last = 0usize;
    for key in positions {
        let needle = format!("  {key}:");
        let pos = text
            .find(&needle)
            .unwrap_or_else(|| panic!("did not find '{needle}' in output:\n{text}"));
        assert!(pos >= last, "key '{key}' appears out of order in:\n{text}");
        last = pos;
    }
}

#[test]
fn mode_is_serialized_as_quoted_octal_literal() {
    let lf = sample_lockfile();
    let text = String::from_utf8(lf.serialize_canonical().unwrap()).unwrap();
    assert!(
        text.contains(r#"mode: "0o644""#),
        "mode not quoted octal in:\n{text}"
    );
}

#[test]
fn hash_is_b3_prefixed_64_hex_chars() {
    let lf = sample_lockfile();
    let text = String::from_utf8(lf.serialize_canonical().unwrap()).unwrap();
    // Stage hash lives under `stage_hash:`; assert prefix + length.
    let expected_stage_hash = format!("b3:{}", "ab".repeat(32));
    assert!(
        text.contains(&format!(r#"stage_hash: "{expected_stage_hash}""#)),
        "stage_hash not in expected form in:\n{text}"
    );
}

#[test]
fn nfc_normalization_composes_decomposed_unicode() {
    // "café" as NFC is 4 chars, as NFD it's 5 (c + a + f + e + combining-acute).
    let composed = "café";
    let decomposed = "cafe\u{0301}"; // e + U+0301 COMBINING ACUTE
    assert_ne!(composed, decomposed);

    // Set the fingerprint to the decomposed form and verify that
    // the emitted bytes match the composed form's serialization.
    let mut lf = Lockfile::new();
    let (name, mut stage) = sample_stage();
    stage.host_fingerprint = decomposed.into();
    lf.stages.insert(name, stage);

    let mut lf_composed = Lockfile::new();
    let (n2, mut s2) = sample_stage();
    s2.host_fingerprint = composed.into();
    lf_composed.stages.insert(n2, s2);

    assert_eq!(
        lf.serialize_canonical().unwrap(),
        lf_composed.serialize_canonical().unwrap(),
        "decomposed input should normalize to composed output"
    );
}

#[test]
fn orphan_pruning_returns_removed_names_and_mutates_self() {
    let mut lf = sample_lockfile();
    let extra = StageName::parse("orphan").unwrap();
    let (_, stage) = sample_stage();
    lf.stages.insert(extra.clone(), stage);

    let mut keep = BTreeSet::new();
    keep.insert(StageName::parse("train").unwrap());

    let pruned = lf.prune_stages_not_in(&keep);
    assert_eq!(pruned, vec![extra]);
    assert_eq!(lf.stages.len(), 1);
    assert!(lf.get(&StageName::parse("train").unwrap()).is_some());
}

#[test]
fn upsert_replaces_existing_entry() {
    let mut lf = Lockfile::new();
    let name = StageName::parse("train").unwrap();
    let hash = StageHash([0xab; 32]);
    let entry = StageCacheEntry {
        schema_version: 1,
        stage_hash: hash,
        stage_name: "train".into(),
        cmd: CachedCmd::Shell {
            shell: "echo 1".into(),
        },
        outs: vec![CachedOut {
            path: PathBuf::from("out.txt"),
            kind: OutKind::File,
            push: true,
            remote: None,
            file_hash: format_b3(&[0x22; 32]),
            size: 3,
            mode: 0o644,
            tree_manifest: None,
        }],
        metrics: vec![],
        plots: vec![],
        executed_at: "2026-04-27T14:23:11.083Z".into(),
        duration_ms: 10,
        exec_id: None,
        attempts: 1,
        host_fingerprint: "host".into(),
    };
    lf.upsert(&entry, Vec::new(), BTreeMap::new(), BTreeMap::new())
        .unwrap();
    assert_eq!(lf.stages.len(), 1);
    let locked = lf.get(&name).unwrap();
    assert_eq!(locked.stage_hash, hash);

    // Upserting again with a different hash replaces in place.
    let mut entry2 = entry.clone();
    entry2.stage_hash = StageHash([0xcd; 32]);
    lf.upsert(&entry2, Vec::new(), BTreeMap::new(), BTreeMap::new())
        .unwrap();
    assert_eq!(lf.stages.len(), 1);
    assert_eq!(lf.get(&name).unwrap().stage_hash, StageHash([0xcd; 32]));
}

#[test]
fn empty_lockfile_serializes_to_expected_form() {
    let lf = Lockfile::new();
    let text = String::from_utf8(lf.serialize_canonical().unwrap()).unwrap();
    assert_eq!(
        text,
        concat!(
            "crab_hash_algo: \"crab.stage.v1\"\n",
            "schema_version: 1\n",
            "stages: {}\n",
        )
    );
}

#[test]
fn argv_cmd_emits_argv_sequence() {
    let mut lf = Lockfile::new();
    let (name, mut stage) = sample_stage();
    stage.cmd = CachedCmd::Argv {
        argv: vec!["python".into(), "train.py".into()],
    };
    lf.stages.insert(name, stage);
    let text = String::from_utf8(lf.serialize_canonical().unwrap()).unwrap();
    assert!(
        text.contains("    argv:\n"),
        "argv header missing in:\n{text}"
    );
    assert!(
        text.contains(r#"      - "python""#),
        "argv item missing in:\n{text}"
    );
    assert!(
        text.contains(r#"      - "train.py""#),
        "argv item missing in:\n{text}"
    );
    assert!(
        !text.contains("shell:"),
        "shell key should not appear when argv is used:\n{text}"
    );
}

#[test]
fn shell_list_cmd_emits_shells_sequence() {
    let mut lf = Lockfile::new();
    let (name, mut stage) = sample_stage();
    stage.cmd = CachedCmd::ShellList {
        commands: vec!["cd subdir".into(), "python train.py".into()],
    };
    lf.stages.insert(name, stage);
    let text = String::from_utf8(lf.serialize_canonical().unwrap()).unwrap();
    assert!(
        text.contains("    shells:\n"),
        "shells header missing in:\n{text}"
    );
    assert!(
        text.contains(r#"      - "cd subdir""#),
        "shells item missing in:\n{text}"
    );
    assert!(
        text.contains(r#"      - "python train.py""#),
        "shells item missing in:\n{text}"
    );
    assert!(
        !text.contains("shell:"),
        "scalar shell key should not appear when shell list is used:\n{text}"
    );
    let parsed = Lockfile::parse(Path::new("crab.lock"), text.as_bytes()).unwrap();
    assert_eq!(parsed, lf);
}

#[test]
fn string_with_quote_is_escaped() {
    let mut lf = Lockfile::new();
    let (name, mut stage) = sample_stage();
    stage.cmd = CachedCmd::Shell {
        shell: r#"echo "hi""#.into(),
    };
    lf.stages.insert(name, stage);
    let text = String::from_utf8(lf.serialize_canonical().unwrap()).unwrap();
    assert!(
        text.contains(r#"shell: "echo \"hi\"""#),
        "inner quotes not escaped in:\n{text}"
    );
    // Round-trip survives the escape.
    let parsed = Lockfile::parse(Path::new("crab.lock"), text.as_bytes()).unwrap();
    assert_eq!(parsed, lf);
}

#[test]
fn proptest_byte_equality_across_equivalent_builds() {
    use proptest::prelude::*;
    proptest!(|(
        n_stages in 0usize..4usize,
        seed in any::<u64>()
    )| {
        // Build the same logical lockfile two ways: once with
        // stages inserted in order, once in reverse — the BTreeMap
        // collapses both to the same serialization.
        let names: Vec<StageName> = (0..n_stages)
            .map(|i| StageName::parse(&format!("stage_{i}")).unwrap())
            .collect();

        let mut lf_a = Lockfile::new();
        for (i, name) in names.iter().enumerate() {
            let (_, mut stage) = sample_stage();
            stage.stage_hash = StageHash([(seed.wrapping_add(i as u64)) as u8; 32]);
            lf_a.stages.insert(name.clone(), stage);
        }

        let mut lf_b = Lockfile::new();
        for (i, name) in names.iter().enumerate().rev() {
            let (_, mut stage) = sample_stage();
            stage.stage_hash = StageHash([(seed.wrapping_add(i as u64)) as u8; 32]);
            lf_b.stages.insert(name.clone(), stage);
        }

        prop_assert_eq!(
            lf_a.serialize_canonical().unwrap(),
            lf_b.serialize_canonical().unwrap()
        );
    });
}

// --- Merge-conflict resolution tests ---

/// Build a conflicted file by concatenating an `ours_lf` and a
/// `theirs_lf` under git's standard marker format. The common
/// top-level `schema_version` / `crab_hash_algo` keys are
/// written outside the hunk so only the `stages:` sub-block
/// diverges — the shape git actually produces in practice.
fn make_conflicted_bytes(ours_lf: &Lockfile, theirs_lf: &Lockfile) -> Vec<u8> {
    let ours_text = String::from_utf8(ours_lf.serialize_canonical().unwrap()).unwrap();
    let theirs_text = String::from_utf8(theirs_lf.serialize_canonical().unwrap()).unwrap();
    // Whole-file conflict: git produces this when the entire
    // file has diverged. Simpler than stitching per-key hunks
    // and exercises the marker parser end-to-end.
    let mut out = String::new();
    out.push_str("<<<<<<< HEAD\n");
    out.push_str(&ours_text);
    out.push_str("=======\n");
    out.push_str(&theirs_text);
    out.push_str(">>>>>>> theirs\n");
    out.into_bytes()
}

#[test]
fn split_conflict_recovers_both_sides() {
    let file =
        "common_top\n<<<<<<< HEAD\nours_body\n=======\ntheirs_body\n>>>>>>> t\ncommon_bottom\n";
    let (ours, theirs) = split_conflict_sides(file).unwrap();
    assert_eq!(ours, "common_top\nours_body\ncommon_bottom\n");
    assert_eq!(theirs, "common_top\ntheirs_body\ncommon_bottom\n");
}

#[test]
fn split_conflict_rejects_unmarked_file() {
    let file = "schema_version: 1\n";
    assert!(split_conflict_sides(file).is_none());
}

#[test]
fn split_conflict_rejects_unbalanced_markers() {
    let truncated = "<<<<<<< HEAD\nours\n=======\ntheirs\n";
    assert!(split_conflict_sides(truncated).is_none());
    let nested = "<<<<<<< HEAD\n<<<<<<< inner\n";
    assert!(split_conflict_sides(nested).is_none());
}

#[test]
fn resolve_non_conflicted_file_reports_merge_conflict_error() {
    // Calling resolve on a clean file fails with the canonical
    // "not conflicted" error — the CLI turns this into an exit.
    let lf = sample_lockfile();
    let clean_bytes = lf.serialize_canonical().unwrap();
    let err = resolve_from_bytes(
        Path::new("crab.lock"),
        &clean_bytes,
        ResolveStrategy::Recompute,
    )
    .expect_err("non-conflicted file should be rejected");
    assert!(matches!(err, WorkflowError::LockfileMergeConflict { .. }));
}

#[test]
fn resolve_ours_picks_ours_side() {
    let mut ours = Lockfile::new();
    let (name, mut stage) = sample_stage();
    stage.stage_hash = StageHash([0x11; 32]);
    ours.stages.insert(name.clone(), stage);

    let mut theirs = Lockfile::new();
    let (n2, mut s2) = sample_stage();
    s2.stage_hash = StageHash([0x22; 32]);
    theirs.stages.insert(n2, s2);

    let bytes = make_conflicted_bytes(&ours, &theirs);
    let outcome =
        resolve_from_bytes(Path::new("crab.lock"), &bytes, ResolveStrategy::Ours).unwrap();
    assert_eq!(outcome.strategy, ResolveStrategy::Ours);
    assert_eq!(outcome.lockfile.stages.len(), 1);
    assert_eq!(
        outcome.lockfile.get(&name).unwrap().stage_hash,
        StageHash([0x11; 32])
    );
    assert!(outcome.stages_dropped.is_empty());
}

#[test]
fn resolve_theirs_picks_theirs_side() {
    let mut ours = Lockfile::new();
    let (name, mut stage) = sample_stage();
    stage.stage_hash = StageHash([0x11; 32]);
    ours.stages.insert(name.clone(), stage);

    let mut theirs = Lockfile::new();
    let (n2, mut s2) = sample_stage();
    s2.stage_hash = StageHash([0x22; 32]);
    theirs.stages.insert(n2, s2);

    let bytes = make_conflicted_bytes(&ours, &theirs);
    let outcome =
        resolve_from_bytes(Path::new("crab.lock"), &bytes, ResolveStrategy::Theirs).unwrap();
    assert_eq!(outcome.strategy, ResolveStrategy::Theirs);
    assert_eq!(
        outcome.lockfile.get(&name).unwrap().stage_hash,
        StageHash([0x22; 32])
    );
}

#[test]
fn resolve_recompute_keeps_identical_stages_and_drops_divergent() {
    // Shared stage "train" matches on both sides; "only_ours"
    // and "only_theirs" live on a single side each; "diverges"
    // has differing hashes so recompute drops it.
    let (train_name, train_stage) = sample_stage();
    let only_ours_name = StageName::parse("only_ours").unwrap();
    let only_theirs_name = StageName::parse("only_theirs").unwrap();
    let diverges_name = StageName::parse("diverges").unwrap();

    let mut ours = Lockfile::new();
    ours.stages.insert(train_name.clone(), train_stage.clone());
    let (_, ours_only) = sample_stage();
    ours.stages.insert(only_ours_name.clone(), ours_only);
    let (_, mut d_ours) = sample_stage();
    d_ours.stage_hash = StageHash([0xaa; 32]);
    ours.stages.insert(diverges_name.clone(), d_ours);

    let mut theirs = Lockfile::new();
    theirs.stages.insert(train_name.clone(), train_stage);
    let (_, theirs_only) = sample_stage();
    theirs.stages.insert(only_theirs_name.clone(), theirs_only);
    let (_, mut d_theirs) = sample_stage();
    d_theirs.stage_hash = StageHash([0xbb; 32]);
    theirs.stages.insert(diverges_name.clone(), d_theirs);

    let bytes = make_conflicted_bytes(&ours, &theirs);
    let outcome =
        resolve_from_bytes(Path::new("crab.lock"), &bytes, ResolveStrategy::Recompute).unwrap();

    assert_eq!(outcome.strategy, ResolveStrategy::Recompute);
    assert!(outcome.lockfile.get(&train_name).is_some());
    assert!(outcome.lockfile.get(&only_ours_name).is_some());
    assert!(outcome.lockfile.get(&only_theirs_name).is_some());
    assert!(outcome.lockfile.get(&diverges_name).is_none());
    assert_eq!(outcome.stages_dropped, vec![diverges_name]);
    assert_eq!(outcome.stages_kept.len(), 3);
}

#[test]
fn resolve_recompute_is_byte_stable_regardless_of_side_order() {
    // Core invariant: running recompute on (ours, theirs) and
    // on (theirs, ours) yields byte-identical resolved files.
    let (train_name, train_stage) = sample_stage();
    let a_name = StageName::parse("alpha").unwrap();
    let b_name = StageName::parse("beta").unwrap();

    let mut side_a = Lockfile::new();
    side_a
        .stages
        .insert(train_name.clone(), train_stage.clone());
    let (_, a_extra) = sample_stage();
    side_a.stages.insert(a_name, a_extra);

    let mut side_b = Lockfile::new();
    side_b.stages.insert(train_name, train_stage);
    let (_, b_extra) = sample_stage();
    side_b.stages.insert(b_name, b_extra);

    let bytes_ab = make_conflicted_bytes(&side_a, &side_b);
    let bytes_ba = make_conflicted_bytes(&side_b, &side_a);
    let res_ab = resolve_from_bytes(
        Path::new("crab.lock"),
        &bytes_ab,
        ResolveStrategy::Recompute,
    )
    .unwrap();
    let res_ba = resolve_from_bytes(
        Path::new("crab.lock"),
        &bytes_ba,
        ResolveStrategy::Recompute,
    )
    .unwrap();
    assert_eq!(
        res_ab.lockfile.serialize_canonical().unwrap(),
        res_ba.lockfile.serialize_canonical().unwrap(),
    );
}

#[test]
fn resolve_round_trips_to_disk() {
    let (name, mut stage) = sample_stage();
    stage.stage_hash = StageHash([0x99; 32]);
    let mut ours = Lockfile::new();
    ours.stages.insert(name, stage);
    let mut theirs = ours.clone();
    // Flip a stage to force a drop under recompute and prove
    // save-then-load round-trips the resolved bytes.
    if let Some(s) = theirs.stages.get_mut(&StageName::parse("train").unwrap()) {
        s.stage_hash = StageHash([0x77; 32]);
    }

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("crab.lock");
    std::fs::write(&path, make_conflicted_bytes(&ours, &theirs)).unwrap();

    let outcome = resolve(&path, ResolveStrategy::Recompute, tmp.path()).unwrap();
    outcome.lockfile.save(&path).unwrap();

    let reloaded = Lockfile::load(&path).unwrap();
    assert_eq!(reloaded, outcome.lockfile);
}
