use std::{collections::BTreeMap, process::Output, sync::atomic::AtomicBool};

use super::*;

#[test]
fn transparent_errors_convert_without_changing_their_variant() {
    let pack_error = RepackError::from(PackError::Cancelled);
    assert!(matches!(pack_error, RepackError::Pack { .. }));

    let locator_error = RepackError::from(PackLocatorError::InvalidPackLength {
        pack_len: 0,
        minimum: 12,
    });
    assert!(matches!(locator_error, RepackError::Locator { .. }));
}

#[test]
fn geometric_cut_leaves_valid_large_prefix_untouched() {
    assert_eq!(geometric_repack_cut(&[1_000, 100, 60, 1], 2), 3);
}

#[test]
fn geometric_cut_skips_an_already_geometric_inventory() {
    assert_eq!(geometric_repack_cut(&[20, 100, 40], 2), 0);
}

#[test]
fn geometric_cut_rolls_every_pack_when_no_stable_prefix_exists() {
    assert_eq!(geometric_repack_cut(&[100, 60, 1], 2), 3);
}

#[test]
fn incremental_cut_waits_for_a_lower_pack_tier_before_rewriting_large_packs() {
    assert_eq!(incremental_repack_cut(&[900, 9], 2), 0);
    assert_eq!(incremental_repack_cut(&[900, 700, 9], 2), 0);
    assert_eq!(incremental_repack_cut(&[900, 700, 9, 9], 2), 2);
    assert_eq!(incremental_repack_cut(&[900, 700], 2), 2);
}

#[test]
fn incremental_cut_keeps_the_largest_pack_out_of_lower_tier_promotions() {
    assert_eq!(incremental_repack_cut(&[900, 700, 600, 400], 2), 3);
}

#[test]
fn incremental_cut_scans_past_a_stable_tiny_tail() {
    assert_eq!(incremental_repack_cut(&[1_000_000, 100, 60, 1], 2), 3);
    assert_eq!(
        incremental_repack_cut(&[1_000_000, 900, 600, 100, 60, 1], 2),
        5
    );
}

#[test]
fn ordered_incremental_cut_preserves_layer_precedence() {
    assert_eq!(incremental_repack_cut_in_order(&[900, 700, 9, 9], 2), 2);
    assert_eq!(incremental_repack_cut_in_order(&[900, 9], 2), 0);
    assert_eq!(incremental_repack_cut_in_order(&[900, 700, 400], 2), 2);
}

#[test]
#[expect(
    clippy::same_item_push,
    reason = "the test models one identical tiny pack per developer push"
)]
fn incremental_cut_keeps_tiny_pushes_logarithmic() {
    let mut packs = vec![1_000_000_u64];
    for _ in 0..1_000 {
        packs.push(1);
        let cut = incremental_repack_cut(&packs, 2);
        if cut != 0 {
            let split = packs.len() - cut;
            let merged = packs[split..].iter().copied().sum();
            packs.truncate(split);
            packs.push(merged);
        }
    }

    assert_eq!(packs.iter().copied().sum::<u64>(), 1_001_000);
    assert_eq!(packs.iter().copied().max(), Some(1_000_000));
    assert!(packs.len() <= 12, "pack count grew to {}", packs.len());
}

#[test]
fn selected_object_repack_rejects_duplicate_ids_before_io() {
    let oid = gix_hash::ObjectId::from([7_u8; 20]);
    let source = RepackSource {
        canonical_id: "source".to_owned(),
        path: PathBuf::new(),
        index_path: PathBuf::new(),
        reverse_index_path: PathBuf::new(),
        size: 0,
        object_count: 0,
        verified_identity: None,
    };

    let error = repack_selected_objects(
        &[source],
        &[oid, oid],
        Workplace::unlimited(&std::env::temp_dir()),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        RepackError::SelectedObjectSet { reason, .. }
            if reason == "selected object IDs must be unique"
    ));
}

#[test]
fn shallow_fetch_repack_includes_new_side_history_but_not_shallow_parent() -> Result<(), RepackError>
{
    let root = tempfile::tempdir().map_err(|source| io_error("create test root", source))?;
    let repository = root.path().join("repository");
    run_git(
        Command::new("git")
            .arg("init")
            .arg("--quiet")
            .arg(&repository),
        "initialize shallow-fetch test repository",
    )?;
    run_git(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["config", "user.name", "Crab Test"]),
        "configure shallow-fetch test name",
    )?;
    run_git(
        Command::new("git").arg("-C").arg(&repository).args([
            "config",
            "user.email",
            "crab@example.invalid",
        ]),
        "configure shallow-fetch test email",
    )?;

    std::fs::write(repository.join("root.txt"), b"root\n")
        .map_err(|source| io_error("write root file", source))?;
    commit_all(&repository, "root")?;
    let root_commit = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-parse", "HEAD"]),
        "resolve root commit",
    )?;
    let main_branch = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["branch", "--show-current"]),
        "resolve main branch",
    )?;

    std::fs::write(repository.join("main-parent.txt"), b"main parent\n")
        .map_err(|source| io_error("write main parent file", source))?;
    commit_all(&repository, "main parent")?;
    let shallow_parent = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-parse", "HEAD"]),
        "resolve shallow parent",
    )?;
    std::fs::write(repository.join("shallow-tip.txt"), b"shallow tip\n")
        .map_err(|source| io_error("write shallow tip file", source))?;
    commit_all(&repository, "shallow tip")?;
    let shallow_tip = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-parse", "HEAD"]),
        "resolve shallow tip",
    )?;

    run_git(
        Command::new("git").arg("-C").arg(&repository).args([
            "checkout",
            "--quiet",
            "-b",
            "side",
            &root_commit,
        ]),
        "create side branch",
    )?;
    std::fs::write(repository.join("side.txt"), b"side history\n")
        .map_err(|source| io_error("write side file", source))?;
    commit_all(&repository, "side history")?;
    let side_commit = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-parse", "HEAD"]),
        "resolve side commit",
    )?;
    run_git(
        Command::new("git").arg("-C").arg(&repository).args([
            "tag",
            "--annotate",
            "--message=included tag",
            "included-tag",
            &side_commit,
        ]),
        "create included shallow-fetch tag",
    )?;
    let included_tag = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-parse", "included-tag^{tag}"]),
        "resolve included tag object",
    )?;
    run_git(
        Command::new("git").arg("-C").arg(&repository).args([
            "tag",
            "--annotate",
            "--message=excluded tag",
            "excluded-tag",
            &shallow_parent,
        ]),
        "create excluded shallow-fetch tag",
    )?;
    let excluded_tag = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-parse", "excluded-tag^{tag}"]),
        "resolve excluded tag object",
    )?;
    run_git(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .arg("checkout")
            .arg("--quiet")
            .arg(&main_branch),
        "restore main branch",
    )?;
    run_git(
        Command::new("git").arg("-C").arg(&repository).args([
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "merge side",
            "side",
        ]),
        "merge side history",
    )?;
    let want = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-parse", "HEAD"]),
        "resolve merged tip",
    )?;

    let source = source_descriptor(snapshot_pack(
        &repository,
        root.path(),
        "shallow-fetch-source",
    )?)?;
    let oid = |value: &str| {
        gix_hash::ObjectId::from_hex(value.as_bytes()).map_err(|error| {
            io_error(
                "decode shallow-fetch object ID",
                io::Error::new(io::ErrorKind::InvalidData, error),
            )
        })
    };
    let (generated, boundary) = repack_native_fetch(
        &[source],
        &NativeFetch {
            wants: vec![oid(&want)?],
            common_haves: vec![oid(&shallow_tip)?],
            shallow: vec![oid(&shallow_tip)?],
            included_tags: vec![
                IncludedTag {
                    target: oid(&included_tag)?,
                    peeled: oid(&side_commit)?,
                },
                IncludedTag {
                    target: oid(&excluded_tag)?,
                    peeled: oid(&shallow_parent)?,
                },
            ],
            ..NativeFetch::default()
        },
        100,
        Workplace::unlimited(root.path()),
    )?;
    assert!(
        boundary.is_empty(),
        "a shallow fetch keeps the client's boundary"
    );
    let pack = generated
        .packs()
        .first()
        .ok_or_else(|| RepackError::SelectedObjectSet {
            pack_id: "shallow-fetch".to_owned(),
            reason: "test generated no pack".to_owned(),
        })?;
    let mut locations =
        PackLocationIter::open(pack.index_path(), pack.reverse_index_path(), pack.pack_size)?;
    let objects = locations
        .by_ref()
        .map(|location| location.map(|location| location.oid))
        .collect::<std::result::Result<Vec<_>, _>>()?;

    assert!(objects.contains(&oid(&want)?));
    assert!(objects.contains(&oid(&side_commit)?));
    assert!(objects.contains(&oid(&included_tag)?));
    assert!(!objects.contains(&oid(&shallow_parent)?));
    assert!(!objects.contains(&oid(&excluded_tag)?));
    Ok(())
}

#[test]
fn native_fetch_matches_git_for_fresh_depth_and_filter_clones() -> Result<(), RepackError> {
    let root = tempfile::tempdir().map_err(|source| io_error("create test root", source))?;
    let repository = root.path().join("repository");
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.arg("-C").arg(&repository).args(args);
        command
    };
    run_git(
        Command::new("git")
            .args(["init", "--quiet"])
            .arg(&repository),
        "initialize native-fetch test repository",
    )?;
    for (key, value) in [
        ("user.name", "Crab Test"),
        ("user.email", "crab@example.invalid"),
        ("uploadpack.allowFilter", "true"),
    ] {
        run_git(
            &mut git(&["config", key, value]),
            "configure native-fetch test repository",
        )?;
    }
    let commit = |name: &str| {
        std::fs::write(repository.join(format!("{name}.txt")), format!("{name}\n"))
            .map_err(|source| io_error("write native-fetch test file", source))?;
        commit_all(&repository, name)?;
        git_output(
            &mut git(&["rev-parse", "HEAD"]),
            "resolve native-fetch commit",
        )
    };
    // c, m, then b and s2, a and s1, and the root at distances 0 to 4: the
    // merge reaches the root along two paths of equal length.
    let root_commit = commit("r")?;
    let main_branch = git_output(
        &mut git(&["branch", "--show-current"]),
        "resolve main branch",
    )?;
    commit("a")?;
    commit("b")?;
    run_git(
        &mut git(&["checkout", "--quiet", "-b", "side", &root_commit]),
        "create native-fetch side branch",
    )?;
    commit("s1")?;
    commit("s2")?;
    run_git(
        &mut git(&["checkout", "--quiet", &main_branch]),
        "restore native-fetch main branch",
    )?;
    run_git(
        &mut git(&["merge", "--quiet", "--no-ff", "-m", "m", "side"]),
        "merge native-fetch side branch",
    )?;
    let tip = commit("c")?;
    let tip = parse_git_oid(&tip, "native-fetch-test")?;
    let source = source_descriptor(snapshot_pack(
        &repository,
        root.path(),
        "native-fetch-source",
    )?)?;
    let url = format!("file://{}", repository.display());

    for (index, (depth, filter)) in [
        (Some(1), None),
        (Some(2), None),
        (Some(3), None),
        (Some(4), None),
        (Some(5), None),
        (Some(6), None),
        (None, Some("blob:none")),
        (Some(3), Some("blob:none")),
        (None, Some("tree:0")),
    ]
    .into_iter()
    .enumerate()
    {
        // Git's own answer: a bare clone through upload-pack over file://.
        let clone = root.path().join(format!("clone-{index}"));
        let mut clone_command = Command::new("git");
        clone_command.args(["clone", "--quiet", "--bare", "--no-tags", "--single-branch"]);
        if let Some(depth) = depth {
            clone_command.arg(format!("--depth={depth}"));
        }
        if let Some(filter) = filter {
            clone_command.arg(format!("--filter={filter}"));
        }
        run_git(
            clone_command.arg(&url).arg(&clone),
            "clone native-fetch test repository",
        )?;
        let expected_shallow = match std::fs::read_to_string(clone.join("shallow")) {
            Ok(shallow) => shallow.lines().map(str::to_owned).collect::<BTreeSet<_>>(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeSet::new(),
            Err(error) => return Err(io_error("read cloned shallow file", error)),
        };
        let expected_objects = git_output(
            Command::new("git").arg("-C").arg(&clone).args([
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname)",
            ]),
            "list cloned objects",
        )?
        .lines()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();

        let (generated, boundary) = repack_native_fetch(
            std::slice::from_ref(&source),
            &NativeFetch {
                wants: vec![tip],
                deepen: depth,
                filter: filter.map(str::to_owned),
                ..NativeFetch::default()
            },
            1_000,
            Workplace::unlimited(root.path()),
        )?;
        let pack = generated
            .packs()
            .first()
            .ok_or_else(|| RepackError::SelectedObjectSet {
                pack_id: "native-fetch-test".to_owned(),
                reason: "test generated no pack".to_owned(),
            })?;
        let objects =
            PackLocationIter::open(pack.index_path(), pack.reverse_index_path(), pack.pack_size)?
                .map(|location| location.map(|location| location.oid.to_string()))
                .collect::<std::result::Result<BTreeSet<_>, _>>()?;
        let boundary = boundary
            .iter()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            (boundary, objects),
            (expected_shallow, expected_objects),
            "depth {depth:?}, filter {filter:?}"
        );
    }

    // A client that has everything gets nothing.
    let known = NativeFetch {
        wants: vec![tip],
        common_haves: vec![tip],
        ..NativeFetch::default()
    };
    let sources = std::slice::from_ref(&source);
    let workplace = Workplace::unlimited(root.path());
    let (generated, _) = repack_native_fetch(sources, &known, 1_000, workplace)?;
    assert!(generated.packs().is_empty());
    Ok(())
}

#[test]
fn geometric_repack_preserves_complete_ref_object_graph() -> Result<(), RepackError> {
    let root = tempfile::tempdir().map_err(|source| io_error("create test root", source))?;
    let repository = root.path().join("repository");
    run_git(
        Command::new("git")
            .arg("init")
            .arg("--quiet")
            .arg(&repository),
        "initialize test repository",
    )?;
    run_git(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["config", "user.name", "Crab Test"]),
        "configure test name",
    )?;
    run_git(
        Command::new("git").arg("-C").arg(&repository).args([
            "config",
            "user.email",
            "crab@example.invalid",
        ]),
        "configure test email",
    )?;
    std::fs::write(repository.join("first.txt"), b"first contents\n")
        .map_err(|source| io_error("write first file", source))?;
    commit_all(&repository, "first")?;
    let first = snapshot_pack(&repository, root.path(), "first")?;
    std::fs::write(repository.join("second.txt"), b"second contents\n")
        .map_err(|source| io_error("write second file", source))?;
    commit_all(&repository, "second")?;
    let second = snapshot_pack(&repository, root.path(), "second")?;
    let tip = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-parse", "HEAD"]),
        "resolve test tip",
    )?;
    let blob = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-parse", "HEAD:first.txt"]),
        "resolve visible blob ref",
    )?;
    let refs = BTreeSet::from([tip, blob]);
    let sources = [source_descriptor(first)?, source_descriptor(second)?];

    let geometric = repack_repository_geometric(&sources, &refs)?;
    assert!(!geometric.packs().is_empty());
    assert!(geometric.packs().len() <= sources.len());
    for pack in geometric.packs() {
        assert!(pack.pack_path().is_file());
        assert!(pack.index_path().is_file());
        assert!(pack.reverse_index_path().is_file());
    }
    let complete = repack_repository_complete(&sources, &refs)?;
    assert_eq!(complete.packs().len(), 1);
    assert!(complete.packs()[0].object_count <= sources.iter().map(|s| s.object_count).sum());
    let selected = consolidate_pack_suffix_with_concurrency(&sources, 2)?;
    assert_eq!(selected.packs().len(), 1);
    assert!(selected.packs()[0].object_count <= sources.iter().map(|s| s.object_count).sum());
    let response =
        consolidate_pack_suffix_for_response(&sources, Workplace::unlimited(root.path()))?;
    assert_eq!(response.packs().len(), 1);
    assert!(response.packs()[0].pack_path().starts_with(root.path()));
    assert_eq!(
        response.packs()[0].object_count,
        selected.packs()[0].object_count
    );
    let committed = consolidate_committed_pack_suffix_with_concurrency(&sources, 2)?;
    assert_eq!(
        committed.packs()[0].object_count,
        selected.packs()[0].object_count
    );

    let selected_oids = git_output(
        Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["rev-list", "--objects", "HEAD"]),
        "list selected test objects",
    )?
    .lines()
    .take(2)
    .filter_map(|line| {
        line.split_whitespace()
            .next()
            .and_then(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).ok())
    })
    .collect::<Vec<_>>();
    assert_eq!(selected_oids.len(), 2);
    let selected =
        repack_selected_objects(&sources, &selected_oids, Workplace::unlimited(root.path()))?;
    assert_eq!(selected.packs().len(), 1);
    assert_eq!(selected.packs()[0].object_count, selected_oids.len() as u64);
    Ok(())
}

#[test]
fn overlapping_consolidation_uses_exact_oid_input() {
    // Run the real overlapping-pack fixture in an isolated child so Trace2
    // observes both maintenance and response commands without global env edits.
    let root = tempfile::tempdir().expect("trace workspace");
    let trace = root.path().join("git-trace.jsonl");
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "repack::tests::geometric_repack_preserves_complete_ref_object_graph",
            "--nocapture",
        ])
        .env("GIT_TRACE2_EVENT", &trace)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.path().join("empty-config"))
        .output()
        .expect("run overlapping-pack fixture");
    assert!(
        output.status.success(),
        "fixture failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let events = std::fs::read_to_string(trace).expect("Git trace");
    let commands = events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("trace event"))
        .filter(|event| event["event"] == "start")
        .filter_map(|event| event["argv"].as_array().cloned())
        .filter(|argv| {
            argv.last().and_then(|arg| arg.as_str()).is_some_and(|arg| {
                Path::new(arg)
                    .file_name()
                    .is_some_and(|name| name == "pack-crab-rollup")
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        commands.len(),
        2,
        "full and response paths rewrite; committed overlap stays compressed"
    );
    assert!(
        commands
            .iter()
            .all(|argv| !argv.iter().any(|arg| arg == "--stdin-packs")),
        "an exact suffix union must not trigger Git's revision/tree hint walk: {commands:?}"
    );
}

#[test]
fn local_reference_bases_do_not_require_origin_reconstruction() {
    let root = tempfile::tempdir().unwrap();
    let repository = root.path().join("source.git");
    initialize_bare_repository(&repository).unwrap();
    let repository_arg = repository.to_str().unwrap();
    let base = vec![b'a'; 64 * 1024];
    let mut target = base.clone();
    target[1024] = b'b';
    let oids = [&base, &target, &b"another object".to_vec()].map(|bytes| {
        String::from_utf8(git_with_stdin(
            &["--git-dir", repository_arg, "hash-object", "-w", "--stdin"],
            bytes,
        ))
        .unwrap()
        .trim()
        .to_owned()
    });
    let sources = [
        [oids[0].clone(), oids[1].clone()],
        [oids[0].clone(), oids[2].clone()],
    ]
    .into_iter()
    .enumerate()
    .map(|(ordinal, selected)| {
        let prefix = root.path().join(format!("source-{ordinal}"));
        let checksum = String::from_utf8(git_with_stdin(
            &[
                "--git-dir",
                repository_arg,
                "pack-objects",
                "--no-delta-base-offset",
                prefix.to_str().unwrap(),
            ],
            (selected.join("\n") + "\n").as_bytes(),
        ))
        .unwrap();
        source_descriptor(PathBuf::from(format!(
            "{}-{}.pack",
            prefix.display(),
            checksum.trim()
        )))
        .unwrap()
    })
    .collect::<Vec<_>>();
    let locations = PackLocationIter::open(
        &sources[0].index_path,
        &sources[0].reverse_index_path,
        sources[0].size,
    )
    .unwrap()
    .collect::<Result<Vec<_>, _>>()
    .unwrap();
    assert!(
        deduplicate::entry_headers(&sources[0].canonical_id, &sources[0].path, &locations)
            .unwrap()
            .any(|entry| matches!(
                entry.unwrap().1,
                gix_pack::data::entry::Header::RefDelta { .. }
            )),
        "fixture must contain an in-pack REF_DELTA"
    );
    assert!(
        selected_pack_ref_delta_base_ids(&sources)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn overlapping_pack_union_preserves_delta_objects_without_duplicates() {
    let root = tempfile::tempdir().unwrap();
    let repository = root.path().join("source.git");
    initialize_bare_repository(&repository).unwrap();
    let repository_arg = repository.to_str().unwrap();
    let base = vec![b'a'; 64 * 1024];
    let mut target = base.clone();
    target[1024] = b'b';
    let unrelated = b"another object".to_vec();
    let objects = [&base, &target, &unrelated];
    let oids = objects.map(|bytes| {
        String::from_utf8(git_with_stdin(
            &["--git-dir", repository_arg, "hash-object", "-w", "--stdin"],
            bytes,
        ))
        .unwrap()
        .trim()
        .to_owned()
    });
    for delta_option in ["--delta-base-offset", "--no-delta-base-offset"] {
        let make_source = |ordinal, selected: &[String]| {
            let prefix = root.path().join(format!("{delta_option}-{ordinal}"));
            let input = selected.join("\n") + "\n";
            let checksum = String::from_utf8(git_with_stdin(
                &[
                    "--git-dir",
                    repository_arg,
                    "pack-objects",
                    delta_option,
                    prefix.to_str().unwrap(),
                ],
                input.as_bytes(),
            ))
            .unwrap();
            source_descriptor(PathBuf::from(format!(
                "{}-{}.pack",
                prefix.display(),
                checksum.trim()
            )))
            .unwrap()
        };
        let entries = |path: &Path| {
            gix_pack::data::input::BytesToEntriesIter::new_from_header(
                BufReader::new(File::open(path).unwrap()),
                gix_pack::data::input::Mode::Verify,
                gix_pack::data::input::EntryDataMode::Keep,
                gix_hash::Kind::Sha1,
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
        };
        let complete = make_source(1, &oids);
        let complete_entries = entries(&complete.path);
        let locations = PackLocationIter::open(
            &complete.index_path,
            &complete.reverse_index_path,
            complete.size,
        )
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
        let delta = complete_entries
            .iter()
            .find(|entry| entry.header.is_delta())
            .expect("fixture must exercise delta preservation");
        let base_oid = match delta.header {
            gix_pack::data::entry::Header::OfsDelta { base_distance } => {
                locations
                    .iter()
                    .find(|location| location.pack_offset == delta.pack_offset - base_distance)
                    .unwrap()
                    .oid
            }
            gix_pack::data::entry::Header::RefDelta { base_id } => base_id,
            _ => unreachable!("selected a delta entry"),
        };
        // Choose Git's actual delta base, not its heuristic object order:
        // the kept delta must resolve through the earlier source's copy.
        let first = make_source(0, &[base_oid.to_string()]);
        let mut payloads = entries(&first.path)
            .into_iter()
            .map(|entry| entry.compressed.unwrap())
            .collect::<Vec<_>>();
        payloads.extend(
            complete_entries
                .iter()
                .zip(&locations)
                .filter(|(_, location)| location.oid != base_oid)
                .map(|(entry, _)| entry.compressed.clone().unwrap()),
        );
        let sources = [first, complete];
        assert!(supports_compressed_committed_consolidation(&sources).unwrap());
        assert!(
            selected_pack_ref_delta_base_ids(&sources)
                .unwrap()
                .is_empty()
        );
        let committed =
            consolidate_committed_pack_suffix_with_delta_bases(&sources, &[], 2).unwrap();
        let committed_pack = &committed.packs()[0];
        assert_eq!(committed_pack.object_count, 3);
        assert_eq!(
            entries(committed_pack.pack_path())
                .into_iter()
                .map(|entry| entry.compressed.unwrap())
                .collect::<Vec<_>>(),
            payloads,
            "committed overlap must retain each compressed payload"
        );
        run_git(
            Command::new("git")
                .args(["verify-pack", "-v"])
                .arg(committed_pack.index_path())
                .stdout(Stdio::null()),
            "verify committed overlapping pack and rebuilt index",
        )
        .unwrap();
        let merged = concatenate_complete_pack_inventory(&sources, root.path()).unwrap();
        assert_eq!(merged.object_count, 3, "{delta_option}");
        let merged_entries = entries(merged.pack_path());
        assert!(
            merged_entries.iter().any(|entry| matches!(
                entry.header,
                gix_pack::data::entry::Header::RefDelta { base_id } if base_id == base_oid
            )),
            "the retained delta must reference the earlier source's base"
        );
        assert_eq!(
            merged_entries
                .into_iter()
                .map(|entry| entry.compressed.unwrap())
                .collect::<Vec<_>>(),
            payloads,
            "compressed payloads must be retained byte-for-byte"
        );
        let destination = root.path().join(format!("destination-{delta_option}.git"));
        initialize_bare_repository(&destination).unwrap();
        let destination_arg = destination.to_str().unwrap();
        git_with_stdin(
            &[
                "--git-dir",
                destination_arg,
                "index-pack",
                "--stdin",
                "--strict",
            ],
            &std::fs::read(merged.pack_path()).unwrap(),
        );
        for (oid, expected) in oids.iter().zip(objects) {
            assert_eq!(
                git_with_stdin(
                    &["--git-dir", destination_arg, "cat-file", "blob", oid],
                    b""
                ),
                *expected
            );
        }
        let reversed = [sources[1].clone(), sources[0].clone()];
        let unchanged = concatenate_complete_pack_inventory(&reversed, root.path()).unwrap();
        assert_eq!(
            std::fs::read(unchanged.pack_path()).unwrap(),
            std::fs::read(&reversed[0].path).unwrap(),
            "an intact source must retain its original offset-delta headers"
        );
    }
}

/// Packs `revs` as a client pushes them, and adds the versions that its deltas need.
fn thin_push(repository: &Path, revs: &str, directory: &Path) -> RepackSource {
    use crate::incoming_pack::{BaseObject, ReceiveLimits, ScratchSpace, quarantine};

    let limits = ReceiveLimits {
        max_pack_bytes: 16 * 1024 * 1024,
        max_objects: 100,
        max_object_bytes: 2 * 1024 * 1024,
        max_inflated_bytes: 16 * 1024 * 1024,
        max_delta_depth: 8,
    };
    let git = |args: &[&str], input: &[u8]| {
        let repository = ["-C", repository.to_str().unwrap()];
        git_with_stdin(&[&repository, args].concat(), input)
    };
    let args = ["pack-objects", "--stdout", "--revs", "--thin", "--quiet"];
    let wire = git(&args, revs.as_bytes());
    let accepted = quarantine(
        wire.as_slice(),
        &ScratchSpace::new(directory, limits),
        limits,
        || false,
        |oid| {
            let data = git(&["cat-file", "blob", &oid.to_string()], b"");
            let kind = gix_object::Kind::Blob;
            Ok(Some(BaseObject { kind, data }.into()))
        },
    )
    .unwrap();
    let prepared = accepted
        .prepare(directory, limits.max_pack_bytes, &AtomicBool::new(false))
        .unwrap()
        .unwrap();
    source_descriptor(prepared.write_files(directory)).unwrap()
}

/// The length of the longest delta chain in a pack that Git finds correct.
fn longest_chain(pack: &Path) -> u32 {
    let index = pack.with_extension("idx");
    let mut command = Command::new("git");
    let report = git_output(
        command.args(["verify-pack", "-v"]).arg(index),
        "verify pack",
    );
    let report = report.unwrap();
    let chains = report.lines().filter_map(|line| {
        let (length, _) = line.strip_prefix("chain length = ")?.split_once(':')?;
        length.parse().ok()
    });
    chains.max().unwrap_or(0)
}

#[test]
fn merged_pushes_to_one_large_file_keep_its_delta_chains_short() -> Result<(), RepackError> {
    let root = tempfile::tempdir().map_err(|source| io_error("create test root", source))?;
    let repository = root.path().join("repository");
    std::fs::create_dir(&repository).unwrap();
    git_with_stdin(&["init", "-q", repository.to_str().unwrap()], b"");
    for (key, value) in [
        ("user.name", "Crab Test"),
        ("user.email", "crab@example.invalid"),
    ] {
        let repository = repository.to_str().unwrap();
        git_with_stdin(&["-C", repository, "config", key, value], b"");
    }
    let mut lines = (0..12_000)
        .map(|line| format!("Line {line}: deterministic content for delta compression\n"))
        .collect::<Vec<_>>();
    let mut versions = Vec::new();
    let mut pushes = Vec::new();
    for version in 0..25 {
        lines[version * 100] = format!("Edit {version}\n");
        versions.push(lines.concat());
        std::fs::write(repository.join("file"), &versions[version]).unwrap();
        commit_all(&repository, &version.to_string())?;
        if version > 0 {
            let push = thin_push(&repository, "HEAD\n^HEAD~1\n", root.path());
            assert_eq!(push.object_count, 4, "a commit, a tree and two versions");
            assert_eq!(longest_chain(&push.path), 1);
            pushes.push(push);
        }
    }

    // Merge them, and then the results, as maintenance does over time.
    let merge = |sources: &[RepackSource]| {
        let merged = consolidate_committed_pack_suffix_with_delta_bases(sources, &[], 2)?;
        let name = format!("{}-{}", sources[0].canonical_id, sources.len());
        let path = root.path().join(name).with_extension("pack");
        let pack = merged.packs()[0].pack_path();
        for extension in ["pack", "idx"] {
            let target = path.with_extension(extension);
            std::fs::copy(pack.with_extension(extension), target).unwrap();
        }
        assert_eq!(merged.packs().len(), 1);
        assert!(longest_chain(&path) <= deduplicate::UNION_DEPTH);
        source_descriptor(path)
    };
    let groups = pushes.chunks(8).map(merge).collect::<Result<Vec<_>, _>>()?;
    let merged = merge(&groups)?;
    let of_all = merge(&pushes)?;
    for pack in [merged, of_all] {
        let bodies = root.path().join(&pack.canonical_id);
        initialize_bare_repository(&bodies)?;
        let bodies = ["--git-dir", bodies.to_str().unwrap()];
        let pack = std::fs::read(&pack.path).unwrap();
        let index = ["index-pack", "--stdin"];
        git_with_stdin(&[&bodies[..], &index[..]].concat(), &pack);
        for version in &versions {
            let blob = gix_object::Kind::Blob;
            let oid = crate::incoming_pack::object_id(blob, version.as_bytes()).to_string();
            let read = ["cat-file", "blob", &oid];
            let stored = git_with_stdin(&[&bodies[..], &read[..]].concat(), b"");
            assert!(stored == version.as_bytes());
        }
    }
    Ok(())
}

#[test]
fn concatenate_complete_pack_inventory_preserves_pack_objects() -> Result<(), RepackError> {
    let root = tempfile::tempdir().map_err(|source| io_error("create test root", source))?;
    let repository = root.path().join("repository.git");
    run_git(
        Command::new("git")
            .arg("init")
            .arg("--bare")
            .arg("--quiet")
            .arg(&repository),
        "initialize concatenation test repository",
    )?;

    let repository_arg = repository.to_str().ok_or_else(|| {
        io_error(
            "encode concatenation test repository path",
            io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"),
        )
    })?;
    let first_data = vec![b'a'; 64 * 1024];
    let first_oid = String::from_utf8(git_with_stdin(
        &["--git-dir", repository_arg, "hash-object", "-w", "--stdin"],
        &first_data,
    ))
    .map_err(|error| {
        io_error(
            "decode first concatenation test object",
            io::Error::new(io::ErrorKind::InvalidData, error),
        )
    })?
    .trim()
    .to_owned();
    let mut first_delta_data = first_data.clone();
    first_delta_data[1_024] = b'b';
    let first_delta_oid = String::from_utf8(git_with_stdin(
        &["--git-dir", repository_arg, "hash-object", "-w", "--stdin"],
        &first_delta_data,
    ))
    .map_err(|error| {
        io_error(
            "decode first delta concatenation test object",
            io::Error::new(io::ErrorKind::InvalidData, error),
        )
    })?
    .trim()
    .to_owned();
    let second_oid = String::from_utf8(git_with_stdin(
        &["--git-dir", repository_arg, "hash-object", "-w", "--stdin"],
        b"second concatenation object\n",
    ))
    .map_err(|error| {
        io_error(
            "decode second concatenation test object",
            io::Error::new(io::ErrorKind::InvalidData, error),
        )
    })?
    .trim()
    .to_owned();

    let first_prefix = root.path().join("first");
    let first_prefix_arg = first_prefix.to_str().ok_or_else(|| {
        io_error(
            "encode first concatenation pack path",
            io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"),
        )
    })?;
    let first_hash = String::from_utf8(git_with_stdin(
        &[
            "--git-dir",
            repository_arg,
            "pack-objects",
            "--delta-base-offset",
            first_prefix_arg,
        ],
        format!("{first_oid}\n{first_delta_oid}\n").as_bytes(),
    ))
    .map_err(|error| {
        io_error(
            "decode first concatenation pack hash",
            io::Error::new(io::ErrorKind::InvalidData, error),
        )
    })?
    .trim()
    .to_owned();
    let second_prefix = root.path().join("second");
    let second_prefix_arg = second_prefix.to_str().ok_or_else(|| {
        io_error(
            "encode second concatenation pack path",
            io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"),
        )
    })?;
    let second_hash = String::from_utf8(git_with_stdin(
        &[
            "--git-dir",
            repository_arg,
            "pack-objects",
            "--delta-base-offset",
            second_prefix_arg,
        ],
        format!("{second_oid}\n").as_bytes(),
    ))
    .map_err(|error| {
        io_error(
            "decode second concatenation pack hash",
            io::Error::new(io::ErrorKind::InvalidData, error),
        )
    })?
    .trim()
    .to_owned();
    let first = source_descriptor(root.path().join(format!("first-{first_hash}.pack")))?;
    let first_pack_info = git_output(
        Command::new("git")
            .arg("verify-pack")
            .arg("-v")
            .arg(first.path.with_extension("idx")),
        "inspect first concatenation test pack",
    )?;
    assert!(
        first_pack_info
            .lines()
            .any(|line| line.split_whitespace().count() >= 6),
        "first test pack should contain a delta entry"
    );
    let second = source_descriptor(root.path().join(format!("second-{second_hash}.pack")))?;
    let sources = [first, second];

    // A valid index pair from a different verified body must fail even
    // when the compressed path gathers its inventory during dependency discovery.
    let mut mismatched = sources[0].clone();
    mismatched.verified_identity = Some(VerifiedPackIdentity {
        git_sha1: [0; 20],
        content_hash: hash_file(&mismatched.path)?.0,
    });
    assert!(matches!(
        consolidate_committed_pack_suffix_with_concurrency(&[mismatched], 1),
        Err(RepackError::SourceIntegrity { .. })
    ));

    let concatenated = concatenate_complete_pack_inventory(&sources, root.path())?;
    assert_eq!(concatenated.object_count, 3);
    let index_path = concatenated.pack_path().with_extension("idx");
    let reverse_index_path = concatenated.pack_path().with_extension("rev");
    assert!(!index_path.exists());
    run_git(
        Command::new("git")
            .arg("index-pack")
            .arg("--strict")
            .arg("--index-version=2")
            .arg("-o")
            .arg(&index_path)
            .arg(concatenated.pack_path())
            .stdout(Stdio::null()),
        "index concatenated response pack",
    )?;
    write_pack_reverse_index(&index_path, &reverse_index_path)?;
    let mut locations =
        PackLocationIter::open(&index_path, &reverse_index_path, concatenated.pack_size)?;
    let mut actual = Vec::new();
    for location in &mut locations {
        let location = location?;
        actual.push(location.oid);
    }
    actual.sort_unstable();
    let mut expected = vec![
        gix_hash::ObjectId::from_hex(first_oid.as_bytes()).map_err(|error| {
            io_error(
                "decode first test object ID",
                io::Error::new(io::ErrorKind::InvalidData, error),
            )
        })?,
        gix_hash::ObjectId::from_hex(first_delta_oid.as_bytes()).map_err(|error| {
            io_error(
                "decode first delta test object ID",
                io::Error::new(io::ErrorKind::InvalidData, error),
            )
        })?,
        gix_hash::ObjectId::from_hex(second_oid.as_bytes()).map_err(|error| {
            io_error(
                "decode second test object ID",
                io::Error::new(io::ErrorKind::InvalidData, error),
            )
        })?,
    ];
    expected.sort_unstable();
    assert_eq!(actual, expected);
    let consolidated = consolidate_pack_suffix_with_concurrency(&sources, 2)?;
    let consolidated_pack =
        consolidated
            .packs()
            .first()
            .ok_or_else(|| RepackError::SourceIntegrity {
                pack_id: "concatenation-fast-path".to_owned(),
                reason: "disjoint consolidation produced no pack".to_owned(),
            })?;
    assert_eq!(consolidated_pack.pack_id, concatenated.pack_id);
    assert_eq!(consolidated_pack.object_count, expected.len() as u64);
    assert_eq!(
        std::fs::read(consolidated_pack.index_path())
            .map_err(|source| io_error("read rebuilt concatenated index", source))?,
        std::fs::read(&index_path)
            .map_err(|source| io_error("read Git concatenated index", source))?,
    );
    run_git(
        Command::new("git")
            .arg("verify-pack")
            .arg("-v")
            .arg(consolidated_pack.index_path())
            .stdout(Stdio::null()),
        "verify concatenated maintenance index with Git",
    )?;
    let committed = consolidate_committed_pack_suffix_with_concurrency(&sources, 2)?;
    let committed_pack = committed
        .packs()
        .first()
        .ok_or_else(|| RepackError::SourceIntegrity {
            pack_id: "committed-concatenation-fast-path".to_owned(),
            reason: "committed disjoint consolidation produced no pack".to_owned(),
        })?;
    assert_eq!(committed_pack.pack_id, concatenated.pack_id);
    assert_eq!(committed_pack.object_count, expected.len() as u64);
    run_git(
        Command::new("git")
            .arg("verify-pack")
            .arg("-v")
            .arg(committed_pack.index_path())
            .stdout(Stdio::null()),
        "verify committed concatenation index with Git",
    )?;
    assert!(source_pack_inventory_matches_object_ids(
        &sources, &expected
    )?);
    assert!(source_pack_inventory_covers_object_ids(
        &sources, &expected
    )?);
    let duplicate_sources = [sources[0].clone(), sources[1].clone(), sources[1].clone()];
    assert!(!source_pack_inventory_matches_object_ids(
        &duplicate_sources,
        &expected,
    )?);
    assert!(source_pack_inventory_covers_object_ids(
        &duplicate_sources,
        &expected,
    )?);
    assert!(!source_pack_inventory_matches_object_ids(
        &sources,
        &expected[..expected.len() - 1],
    )?);
    Ok(())
}

#[test]
fn concatenate_complete_pack_inventory_closes_a_cross_pack_ref_delta() -> Result<(), RepackError> {
    let root = tempfile::tempdir().map_err(|source| io_error("create cross-pack root", source))?;
    let limits = crate::incoming_pack::ReceiveLimits {
        max_pack_bytes: 16 * 1024 * 1024,
        max_objects: 4,
        max_object_bytes: 2 * 1024 * 1024,
        max_inflated_bytes: 4 * 1024 * 1024,
        max_delta_depth: 8,
    };
    let cancelled = AtomicBool::new(false);
    let base = vec![b'a'; 64 * 1024];
    let mut target = base.clone();
    target[32 * 1024] = b'b';
    let base_oid = crate::incoming_pack::object_id(gix_object::Kind::Blob, &base);
    let target_oid = crate::incoming_pack::object_id(gix_object::Kind::Blob, &target);
    let base_pack = crate::incoming_pack::IncomingPack::from_generated_objects(
        [(gix_object::Kind::Blob, base.clone())],
        root.path(),
        limits,
        || false,
    )
    .map_err(|source| RepackError::SourceIntegrity {
        pack_id: "concat-base".to_owned(),
        reason: source.to_string(),
    })?
    .prepare(root.path(), 16 * 1024 * 1024, &cancelled)
    .map_err(|source| RepackError::SourceIntegrity {
        pack_id: "concat-base".to_owned(),
        reason: source.to_string(),
    })?
    .ok_or_else(|| RepackError::SourceIntegrity {
        pack_id: "concat-base".to_owned(),
        reason: "base fixture produced no pack".to_owned(),
    })?;
    let dependent_pack = crate::incoming_pack::IncomingPack::from_generated_objects(
        [(gix_object::Kind::Blob, target.clone())],
        root.path(),
        limits,
        || false,
    )
    .map_err(|source| RepackError::SourceIntegrity {
        pack_id: "concat-dependent".to_owned(),
        reason: source.to_string(),
    })?
    .prepare_with_external_delta_bases(
        root.path(),
        16 * 1024 * 1024,
        &cancelled,
        &BTreeMap::from([(target_oid, base_oid)]),
        &BTreeMap::from([(
            target_oid,
            crate::incoming_pack::ExternalDeltaBase::new(
                base_oid,
                gix_object::Kind::Blob,
                base.clone(),
                0,
            ),
        )]),
        8,
        2 * 1024 * 1024,
    )
    .map_err(|source| RepackError::SourceIntegrity {
        pack_id: "concat-dependent".to_owned(),
        reason: source.to_string(),
    })?
    .ok_or_else(|| RepackError::SourceIntegrity {
        pack_id: "concat-dependent".to_owned(),
        reason: "dependent fixture produced no pack".to_owned(),
    })?;

    let sources = [
        source_descriptor(dependent_pack.write_files(root.path()))?,
        source_descriptor(base_pack.write_files(root.path()))?,
    ];
    let concatenated = concatenate_complete_pack_inventory(&sources, root.path())?;
    let repository = root.path().join("concatenated.git");
    initialize_bare_repository(&repository)?;
    let repository_arg = repository.to_str().ok_or_else(|| {
        io_error(
            "encode concatenated repository path",
            io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"),
        )
    })?;
    git_with_stdin(
        &[
            "--git-dir",
            repository_arg,
            "index-pack",
            "--fix-thin",
            "--stdin",
        ],
        &std::fs::read(concatenated.pack_path())
            .map_err(|source| io_error("read concatenated thin pack", source))?,
    );
    let target_hex = target_oid.to_string();
    let base_hex = base_oid.to_string();
    assert_eq!(
        git_with_stdin(
            &["--git-dir", repository_arg, "cat-file", "blob", &target_hex],
            b"",
        ),
        target
    );
    assert_eq!(
        git_with_stdin(
            &["--git-dir", repository_arg, "cat-file", "blob", &base_hex],
            b"",
        ),
        base
    );
    Ok(())
}

#[test]
fn committed_repack_preserves_cross_pack_base_identity_after_source_replacement()
-> Result<(), RepackError> {
    let root = tempfile::tempdir().map_err(|source| io_error("create test root", source))?;
    let limits = crate::incoming_pack::ReceiveLimits {
        max_pack_bytes: 16 * 1024 * 1024,
        max_objects: 10,
        max_object_bytes: 1024 * 1024,
        max_inflated_bytes: 4 * 1024 * 1024,
        max_delta_depth: 8,
    };
    let flag = AtomicBool::new(false);
    let base = vec![b'a'; 256 * 1024];
    let mut target = base.clone();
    target[128 * 1024] = b'b';
    let base_oid = crate::incoming_pack::object_id(gix_object::Kind::Blob, &base);
    let target_oid = crate::incoming_pack::object_id(gix_object::Kind::Blob, &target);
    let base_incoming = crate::incoming_pack::IncomingPack::from_generated_objects(
        [(gix_object::Kind::Blob, base.clone())],
        root.path(),
        limits,
        || false,
    )
    .map_err(|source| RepackError::SourceIntegrity {
        pack_id: "base-fixture".to_owned(),
        reason: source.to_string(),
    })?;
    let base_pack = base_incoming
        .prepare(root.path(), 16 * 1024 * 1024, &flag)
        .map_err(|source| RepackError::SourceIntegrity {
            pack_id: "base-fixture".to_owned(),
            reason: source.to_string(),
        })?
        .ok_or_else(|| RepackError::SourceIntegrity {
            pack_id: "base-fixture".to_owned(),
            reason: "base fixture produced no pack".to_owned(),
        })?;
    let dependent_incoming = crate::incoming_pack::IncomingPack::from_generated_objects(
        [(gix_object::Kind::Blob, target.clone())],
        root.path(),
        limits,
        || false,
    )
    .map_err(|source| RepackError::SourceIntegrity {
        pack_id: "dependent-fixture".to_owned(),
        reason: source.to_string(),
    })?;
    let dependent_pack = dependent_incoming
        .prepare_with_external_delta_bases(
            root.path(),
            16 * 1024 * 1024,
            &flag,
            &BTreeMap::from([(target_oid, base_oid)]),
            &BTreeMap::from([(
                target_oid,
                crate::incoming_pack::ExternalDeltaBase::new(
                    base_oid,
                    gix_object::Kind::Blob,
                    base.clone(),
                    0,
                ),
            )]),
            8,
            1024 * 1024,
        )
        .map_err(|source| RepackError::SourceIntegrity {
            pack_id: "dependent-fixture".to_owned(),
            reason: source.to_string(),
        })?
        .ok_or_else(|| RepackError::SourceIntegrity {
            pack_id: "dependent-fixture".to_owned(),
            reason: "dependent fixture produced no pack".to_owned(),
        })?;
    let auxiliary = |value: &'static [u8], name: &str| {
        let incoming = crate::incoming_pack::IncomingPack::from_generated_objects(
            [(gix_object::Kind::Blob, value.to_vec())],
            root.path(),
            limits,
            || false,
        )
        .map_err(|source| RepackError::SourceIntegrity {
            pack_id: name.to_owned(),
            reason: source.to_string(),
        })?;
        incoming
            .prepare(root.path(), 16 * 1024 * 1024, &flag)
            .map_err(|source| RepackError::SourceIntegrity {
                pack_id: name.to_owned(),
                reason: source.to_string(),
            })?
            .ok_or_else(|| RepackError::SourceIntegrity {
                pack_id: name.to_owned(),
                reason: "auxiliary fixture produced no pack".to_owned(),
            })
    };
    let dependent_auxiliary = auxiliary(b"dependent auxiliary", "dependent-auxiliary")?;
    let base_auxiliary = auxiliary(b"base auxiliary", "base-auxiliary")?;

    let overlapping = b"overlapping auxiliary".to_vec();
    let overlapping_oid = crate::incoming_pack::object_id(gix_object::Kind::Blob, &overlapping);
    let overlapping_pack = |unique: &'static [u8], name: &str| {
        let incoming = crate::incoming_pack::IncomingPack::from_generated_objects(
            [
                (gix_object::Kind::Blob, overlapping.clone()),
                (gix_object::Kind::Blob, unique.to_vec()),
            ],
            root.path(),
            limits,
            || false,
        )
        .map_err(|source| RepackError::SourceIntegrity {
            pack_id: name.to_owned(),
            reason: source.to_string(),
        })?;
        incoming
            .prepare(root.path(), 16 * 1024 * 1024, &flag)
            .map_err(|source| RepackError::SourceIntegrity {
                pack_id: name.to_owned(),
                reason: source.to_string(),
            })?
            .ok_or_else(|| RepackError::SourceIntegrity {
                pack_id: name.to_owned(),
                reason: "overlapping fixture produced no pack".to_owned(),
            })
    };
    let overlapping_a = overlapping_pack(b"unique a", "overlapping-a")?;
    let overlapping_b = overlapping_pack(b"unique b", "overlapping-b")?;
    let rewrite_sources = [
        source_descriptor(dependent_pack.write_files(root.path()))?,
        source_descriptor(base_pack.write_files(root.path()))?,
        source_descriptor(overlapping_a.write_files(root.path()))?,
        source_descriptor(overlapping_b.write_files(root.path()))?,
    ];
    assert!(selected_pack_ref_delta_base_ids(&rewrite_sources)?.is_empty());
    let rewritten = consolidate_committed_pack_suffix_with_delta_bases(
        &rewrite_sources,
        &[RepackDeltaBase {
            oid: base_oid,
            kind: gix_object::Kind::Blob,
            data: base.clone(),
        }],
        2,
    )?;
    let rewritten_pack = rewritten
        .packs()
        .first()
        .ok_or_else(|| RepackError::SourceIntegrity {
            pack_id: "cross-pack-rewrite".to_owned(),
            reason: "cross-pack rewrite produced no pack".to_owned(),
        })?;
    assert_eq!(rewritten_pack.object_count, 5);
    let standalone = root.path().join("standalone.git");
    initialize_bare_repository(&standalone)?;
    let standalone_pack_dir = standalone.join("objects/pack");
    for (source, extension) in [
        (rewritten_pack.pack_path(), "pack"),
        (rewritten_pack.index_path(), "idx"),
        (rewritten_pack.reverse_index_path(), "rev"),
    ] {
        std::fs::copy(
            source,
            standalone_pack_dir.join(format!("pack-rewritten.{extension}")),
        )
        .map_err(|error| io_error("install rewritten pack", error))?;
    }
    let standalone_arg = standalone.to_str().ok_or_else(|| {
        io_error(
            "encode standalone validation repository path",
            io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"),
        )
    })?;
    assert_eq!(
        git_with_stdin(
            &[
                "--git-dir",
                standalone_arg,
                "cat-file",
                "blob",
                &target_oid.to_string()
            ],
            b"",
        ),
        target
    );
    assert_eq!(
        git_with_stdin(
            &[
                "--git-dir",
                standalone_arg,
                "cat-file",
                "blob",
                &overlapping_oid.to_string(),
            ],
            b"",
        ),
        overlapping
    );

    let dependent_sources = [
        source_descriptor(dependent_pack.write_files(root.path()))?,
        source_descriptor(dependent_auxiliary.write_files(root.path()))?,
    ];
    let dependent_repacked = consolidate_committed_pack_suffix_with_delta_bases(
        &dependent_sources,
        &[RepackDeltaBase {
            oid: base_oid,
            kind: gix_object::Kind::Blob,
            data: base.clone(),
        }],
        2,
    )?;
    // Compressed consolidation does not need inflated base bodies. Its
    // replacement must still advertise every dependency on stable packs.
    let without_inflation =
        consolidate_committed_pack_suffix_with_delta_bases(&dependent_sources, &[], 2)?;
    assert_eq!(
        without_inflation.packs()[0].pack_id,
        dependent_repacked.packs()[0].pack_id
    );
    assert_eq!(
        without_inflation.packs()[0].external_delta_bases(),
        dependent_repacked.packs()[0].external_delta_bases()
    );
    let dependent_repacked = without_inflation;
    let base_sources = [
        source_descriptor(base_pack.write_files(root.path()))?,
        source_descriptor(base_auxiliary.write_files(root.path()))?,
    ];
    let base_repacked = consolidate_committed_pack_suffix_with_concurrency(&base_sources, 2)?;
    let repository = root.path().join("validation.git");
    initialize_bare_repository(&repository)?;
    let pack_dir = repository.join("objects/pack");
    for (index, pack) in base_repacked.packs().iter().enumerate() {
        let prefix = pack_dir.join(format!("pack-base-{index}"));
        for (source, extension) in [
            (pack.pack_path(), "pack"),
            (pack.index_path(), "idx"),
            (pack.reverse_index_path(), "rev"),
        ] {
            std::fs::copy(source, prefix.with_extension(extension))
                .map_err(|error| io_error("install cross-pack fixture", error))?;
        }
    }
    let repository_arg = repository.to_str().ok_or_else(|| {
        io_error(
            "encode validation repository path",
            io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"),
        )
    })?;
    let target_hex = target_oid.to_string();
    let base_hex = base_oid.to_string();
    assert_eq!(
        git_with_stdin(
            &["--git-dir", repository_arg, "cat-file", "blob", &base_hex],
            b"",
        ),
        base
    );
    let dependent =
        dependent_repacked
            .packs()
            .first()
            .ok_or_else(|| RepackError::SourceIntegrity {
                pack_id: "dependent-replacement".to_owned(),
                reason: "dependent replacement produced no pack".to_owned(),
            })?;
    assert_eq!(
        dependent.external_delta_bases().get(&target_oid),
        Some(&base_oid)
    );
    git_with_stdin(
        &[
            "--git-dir",
            repository_arg,
            "index-pack",
            "--fix-thin",
            "--stdin",
        ],
        &std::fs::read(dependent.pack_path())
            .map_err(|error| io_error("read dependent replacement pack", error))?,
    );
    assert_eq!(
        git_with_stdin(
            &["--git-dir", repository_arg, "cat-file", "blob", &target_hex],
            b"",
        ),
        target
    );
    run_git(
        Command::new("git")
            .arg(format!("--git-dir={repository_arg}"))
            .args(["update-ref", "refs/tags/cross-pack-target", &target_hex]),
        "pin cross-pack target",
    )?;
    run_git(
        Command::new("git")
            .arg(format!("--git-dir={repository_arg}"))
            .args(["fsck", "--strict", "--full", "--no-reflogs"]),
        "validate cross-pack replacement repository",
    )
}

#[test]
fn repack_git_subprocess_ignores_repository_overrides() -> Result<(), RepackError> {
    let root = tempfile::tempdir().map_err(|source| io_error("create test root", source))?;
    let repository = root.path().join("repository");
    let mut command = Command::new("git");
    command
        .env("GIT_DIR", root.path().join("ambient.git"))
        .env("GIT_WORK_TREE", root.path().join("ambient-worktree"))
        .env("GIT_OBJECT_DIRECTORY", root.path().join("ambient-objects"))
        .env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            root.path().join("ambient-alternates"),
        )
        .env("GIT_SHALLOW_FILE", root.path().join("ambient-shallow"))
        .args(["init", "--quiet"])
        .arg(&repository);

    run_git(&mut command, "initialize isolated test repository")?;

    assert!(repository.join(".git").is_dir());
    assert!(!root.path().join("ambient.git").exists());
    assert!(!root.path().join("ambient-objects").exists());
    Ok(())
}

fn git_with_stdin(args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = Command::new("git")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn git");
    child
        .stdin
        .take()
        .expect("piped git stdin")
        .write_all(input)
        .expect("write git stdin");
    let output = child.wait_with_output().expect("wait for git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn commit_all(repository: &Path, message: &str) -> Result<(), RepackError> {
    run_git(
        Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(["add", "."]),
        "stage test commit",
    )?;
    run_git(
        Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(["commit", "--quiet", "-m", message]),
        "create test commit",
    )
}

fn snapshot_pack(
    repository: &Path,
    destination: &Path,
    name: &str,
) -> Result<PathBuf, RepackError> {
    run_git(
        Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(["repack", "--quiet", "-a", "-d"]),
        "pack test repository",
    )?;
    let source = std::fs::read_dir(repository.join(".git/objects/pack"))
        .map_err(|error| io_error("read test pack directory", error))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "pack")
        })
        .ok_or_else(|| {
            io_error(
                "find test pack",
                io::Error::new(io::ErrorKind::NotFound, "no pack generated"),
            )
        })?;
    let target = destination.join(format!("{name}.pack"));
    let target_index = target.with_extension("idx");
    let target_reverse_index = target.with_extension("rev");
    std::fs::copy(&source, &target).map_err(|error| io_error("copy test pack", error))?;
    std::fs::copy(source.with_extension("idx"), &target_index)
        .map_err(|error| io_error("copy test pack index", error))?;
    let source_reverse_index = source.with_extension("rev");
    if source_reverse_index.is_file() {
        std::fs::copy(source_reverse_index, &target_reverse_index)
            .map_err(|error| io_error("copy test pack reverse index", error))?;
    } else {
        write_pack_reverse_index(&target_index, &target_reverse_index)?;
    }
    Ok(target)
}

fn source_descriptor(path: PathBuf) -> Result<RepackSource, RepackError> {
    let (hash, size) = hash_file(&path)?;
    let canonical_id = blake3::Hash::from_bytes(hash).to_hex().to_string();
    let index_path = path.with_extension("idx");
    let reverse_index_path = path.with_extension("rev");
    if !reverse_index_path.is_file() {
        write_pack_reverse_index(&index_path, &reverse_index_path)?;
    }
    let locations = PackLocationIter::open(&index_path, &reverse_index_path, size)?;
    Ok(RepackSource {
        canonical_id,
        path,
        index_path,
        reverse_index_path,
        size,
        object_count: locations.object_count(),
        verified_identity: None,
    })
}

fn git_output(command: &mut Command, operation: &'static str) -> Result<String, RepackError> {
    let Output { status, stdout, .. } = command
        .output()
        .map_err(|source| io_error(format!("run {operation}"), source))?;
    if !status.success() {
        return Err(RepackError::Git { operation, status });
    }
    String::from_utf8(stdout)
        .map(|value| value.trim().to_owned())
        .map_err(|error| {
            io_error(
                format!("decode {operation}"),
                io::Error::new(io::ErrorKind::InvalidData, error),
            )
        })
}
