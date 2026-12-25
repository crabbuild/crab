use std::process::Command;
use std::sync::{Arc, Mutex};

use crab_storage::{StorageObservation, StorageObserver, StorageOperation};
use object_store::memory::InMemory;
use sha2::{Digest, Sha256};

use super::*;

mod cancellation {
    use super::*;

    #[tokio::test]
    async fn cancellation_during_preparation_does_not_publish_direct_or_coordinated_refs() {
        for coordinated in [false, true] {
            let hooked = Arc::new(crab_storage::test_support::CountingObjectStore::new(
                Arc::new(InMemory::new()),
            ));
            let layout = crab_storage::StoreLayout::new(
                crab_storage::Store::new(hooked.clone()),
                "repos/cancel".to_owned(),
            );
            let base = crab_write::capsule_protocol::initialize(
                &layout,
                &"1".repeat(64),
                "refs/heads/main",
            )
            .await
            .unwrap();
            let transaction = crab_metadata::capsule_protocol::CapsuleTransaction::new(
                base.record().digest(),
                vec![crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                    "refs/heads/main",
                    None,
                    Some("2".repeat(40)),
                    None,
                )],
            )
            .unwrap();
            let capsule = crab_metadata::capsule_protocol::Capsule::build(
                &transaction,
                Vec::new(),
                Vec::new(),
            )
            .unwrap();
            let coordinator = Arc::new(crab_coordination::InMemoryWriteCoordinator::new());
            let config = if coordinated {
                PushConfig {
                    active_active_replication: Some(active_active_replication()),
                    active_active_writer: Some("east".to_owned()),
                    active_active_coordinator: Some(
                        crate::git::push::ActiveActiveWriteCoordinator::new(coordinator.clone()),
                    ),
                    ..PushConfig::default()
                }
            } else {
                PushConfig::default()
            };
            let cancel = CancellationToken::new();
            hooked.cancel_after_put(layout.repo_path("v2/capsules"), cancel.clone());
            let result = publish_capsule(
                &config,
                &layout,
                base,
                &transaction,
                capsule,
                &[],
                &BTreeMap::new(),
                None,
                None,
                &cancel,
            )
            .await;
            assert!(
                matches!(result, Err(CrabError::Cancelled)),
                "coordinated={coordinated}"
            );
            assert!(
                crab_read::capsule_protocol::read_visible_refs(&layout)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                coordinator
                    .repair_snapshot()
                    .await
                    .unwrap()
                    .materialization_gaps
                    .is_empty()
            );
        }
    }
}

#[derive(Default)]
struct RecordingObserver {
    observations: Mutex<Vec<StorageObservation>>,
}

impl RecordingObserver {
    fn count(&self) -> usize {
        self.observations.lock().expect("observer lock").len()
    }
}

impl StorageObserver for RecordingObserver {
    fn started(&self, _operation: StorageOperation) {}

    fn finished(&self, observation: StorageObservation) {
        self.observations
            .lock()
            .expect("observer lock")
            .push(observation);
    }
}

/// Pack exactly `objects` the way a push generates its pack, and return the
/// installed pack with its entries in pack-offset order.
fn generated_pack(
    repository: &Path,
    objects: &[gix_hash::ObjectId],
) -> (
    crab_git::pack::InstalledPack,
    Vec<(gix_hash::ObjectId, u64)>,
) {
    use std::io::Write as _;
    let prefix = repository.join(".git/generated/pack");
    std::fs::create_dir_all(prefix.parent().unwrap()).unwrap();
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["-c", "pack.writeReverseIndex=true", "pack-objects", "-q"])
        .arg("--delta-base-offset")
        .arg(&prefix)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for oid in objects {
        writeln!(stdin, "{oid}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "git pack-objects failed");
    let name = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    let path = |extension| prefix.with_file_name(format!("pack-{name}.{extension}"));
    let installed = crab_git::pack::InstalledPack {
        git_sha1: name.clone(),
        pack_path: path("pack"),
        idx_path: path("idx"),
        rev_path: path("rev"),
    };
    let pack_len = std::fs::metadata(&installed.pack_path).unwrap().len();
    let entries = crab_git::pack_locator::PackLocationIter::open(
        &installed.idx_path,
        &installed.rev_path,
        pack_len,
    )
    .unwrap()
    .map(|location| location.map(|location| (location.oid, location.pack_offset)))
    .collect::<std::result::Result<Vec<_>, _>>()
    .unwrap();
    (installed, entries)
}

fn git(repository: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("Git output is UTF-8")
        .trim()
        .to_owned()
}

fn commit(repository: &Path, contents: &str) -> String {
    std::fs::write(repository.join("tracked.txt"), contents).expect("write fixture");
    git(repository, &["add", "tracked.txt"]);
    git(repository, &["commit", "-m", contents]);
    git(repository, &["rev-parse", "HEAD"])
}

/// The incoming range as a set: neither side promises an order.
fn commit_range(database: &gix_odb::Handle, tip: &str, base: &str) -> Option<BTreeSet<String>> {
    direct_commit_range(
        database,
        tip,
        base,
        &mut Vec::new(),
        &CancellationToken::new(),
    )
    .map(|range| range.iter().map(ToString::to_string).collect())
}

fn rev_list(repository: &Path, tip: &str, base: &str) -> BTreeSet<String> {
    git(repository, &["rev-list", tip, &format!("^{base}")])
        .lines()
        .map(str::to_owned)
        .collect()
}

async fn publish_ref_edits_with_visibility(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    git_dir: &Path,
    edits: Vec<crab_metadata::capsule_protocol::CapsuleRefEdit>,
) {
    let root = crab_write::capsule_protocol::open_root(layout)
        .await
        .expect("open root");
    let visibility = prepare_visibility_delta(
        git_dir,
        &edits,
        &BTreeSet::new(),
        None,
        &CancellationToken::new(),
    )
    .expect("prepare Git visibility");
    let transaction =
        crab_metadata::capsule_protocol::CapsuleTransaction::new(root.record().digest(), edits)
            .expect("build ref transaction");
    let sections = visibility
        .map(|visibility| {
            visibility
                .encode()
                .map(|bytes| {
                    vec![crab_metadata::capsule_protocol::CapsuleSection::new(
                        crab_metadata::capsule_protocol::CapsuleSectionKind::VisibilityDelta,
                        bytes,
                    )]
                })
                .expect("encode Git visibility")
        })
        .unwrap_or_default();
    let capsule =
        crab_metadata::capsule_protocol::Capsule::build(&transaction, Vec::new(), sections)
            .expect("build ref capsule");
    crab_write::capsule_protocol::publish(layout, root, &transaction, capsule)
        .await
        .expect("publish ref transaction");
}

fn active_active_replication() -> crate::replication::ReplicationConfig {
    crate::replication::ReplicationConfig {
        primary: None,
        mode: crate::replication::ReplicationMode::ActiveActive,
        coordinator: Some(crate::replication::ReplicationCoordinatorConfig {
            kind: crate::replication::ReplicationCoordinatorKind::Managed,
            url: "dynamodb://test".to_owned(),
            region: "us-east-1".to_owned(),
            failover_regions: vec!["us-west-2".to_owned()],
            consistency: crate::replication::ReplicationCoordinatorConsistency::Linearizable,
        }),
        writers: vec![
            crate::replication::WriterConfig {
                name: "east".to_owned(),
                url: "crab://east/test".to_owned(),
                region: "us-east-1".to_owned(),
                enabled: true,
            },
            crate::replication::WriterConfig {
                name: "west".to_owned(),
                url: "crab://west/test".to_owned(),
                region: "us-west-2".to_owned(),
                enabled: true,
            },
        ],
        replicas: Vec::new(),
    }
}

#[test]
fn active_active_mirror_plan_passes_protocol_validation() {
    let config = PushConfig {
        mirror_plan_id: Some("a".repeat(64)),
        active_active_replication: Some(active_active_replication()),
        ..PushConfig::default()
    };

    validate_publication_plan_context(&config).unwrap();
}

#[tokio::test]
async fn active_active_capsule_commit_materializes_local_ref_and_retains_repair_proof() {
    let store = crab_storage::Store::new(Arc::new(InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store, "repositories/test".to_owned());
    let base =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let transaction = crab_metadata::capsule_protocol::CapsuleTransaction::new(
        base.record().digest(),
        vec![crab_metadata::capsule_protocol::CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule =
        crab_metadata::capsule_protocol::Capsule::build(&transaction, Vec::new(), Vec::new())
            .unwrap();
    let coordinator = Arc::new(crab_coordination::InMemoryWriteCoordinator::new());
    let config = PushConfig {
        active_active_replication: Some(active_active_replication()),
        active_active_writer: Some("east".to_owned()),
        active_active_coordinator: Some(crate::git::push::ActiveActiveWriteCoordinator::new(
            coordinator.clone(),
        )),
        ..PushConfig::default()
    };
    let attempt = publish_capsule(
        &config,
        &layout,
        base,
        &transaction,
        capsule,
        &[],
        &BTreeMap::new(),
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let CapsulePublishAttempt::Committed(Some(outcome)) = attempt else {
        panic!("active-active capsule publication did not commit");
    };
    assert_eq!(outcome.commit_sequence, 1);
    let view = crab_read::capsule_protocol::open_view(
        &layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 1024 * 1024,
            max_frontier_bytes: 1024 * 1024,
        },
    )
    .await
    .unwrap();
    assert_eq!(view.refs().get("refs/heads/main"), Some(&"2".repeat(40)));
    let repair = coordinator.repair_snapshot().await.unwrap();
    assert_eq!(repair.materialization_gaps.len(), 1);
    assert_eq!(repair.materialization_gaps[0].region, "us-west-2");
    assert_eq!(
        repair.materialization_gaps[0]
            .capsule_publication
            .transaction_id,
        transaction.id().unwrap()
    );
}

#[tokio::test]
async fn active_active_mirror_commit_publishes_receipt_and_replicates_intent() {
    let store = crab_storage::Store::new(Arc::new(InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store, "repositories/test".to_owned());
    let base =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let plan_id = "a".repeat(64);
    let transaction = crab_metadata::capsule_protocol::CapsuleTransaction::for_plan(
        base.record().digest(),
        &plan_id,
        vec![crab_metadata::capsule_protocol::CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule =
        crab_metadata::capsule_protocol::Capsule::build(&transaction, Vec::new(), Vec::new())
            .unwrap();
    let coordinator = Arc::new(crab_coordination::InMemoryWriteCoordinator::new());
    let config = PushConfig {
        mirror_plan_id: Some(plan_id.clone()),
        active_active_replication: Some(active_active_replication()),
        active_active_writer: Some("east".to_owned()),
        active_active_coordinator: Some(crate::git::push::ActiveActiveWriteCoordinator::new(
            coordinator.clone(),
        )),
        ..PushConfig::default()
    };

    let attempt = publish_capsule(
        &config,
        &layout,
        base,
        &transaction,
        capsule,
        &[],
        &BTreeMap::new(),
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(matches!(attempt, CapsulePublishAttempt::Committed(Some(_))));
    let receipt = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
        layout.store(),
        &layout,
        &plan_id,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(receipt.transaction(), &transaction);
    let repair = coordinator.repair_snapshot().await.unwrap();
    assert!(
        repair.materialization_gaps[0]
            .uploaded_objects
            .contains(&layout.capsule_plan_intent_path(&plan_id).to_string())
    );
}

#[tokio::test]
async fn force_rewrite_without_local_remote_tip_preserves_policy_and_visibility() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    for (name, force, lease, deny, succeeds) in [
        ("ordinary", false, None, false, false),
        ("force", true, None, false, true),
        ("lease", false, Some(true), false, true),
        ("stale-lease", true, Some(false), false, false),
        ("deny-force", true, None, true, false),
        ("deny-lease", false, Some(true), true, false),
    ] {
        let source = tempfile::tempdir().expect("source repository");
        git(source.path(), &["init", "-b", "main"]);
        git(source.path(), &["config", "user.name", "Crab Test"]);
        git(
            source.path(),
            &["config", "user.email", "crab@example.invalid"],
        );
        let first = commit(source.path(), "first");
        let contender_root = tempfile::tempdir().expect("contender directory");
        let contender = contender_root.path().join("repo");
        git(
            contender_root.path(),
            &[
                "clone",
                "--no-local",
                source.path().to_str().unwrap(),
                "repo",
            ],
        );
        git(&contender, &["config", "user.name", "Crab Test"]);
        git(
            &contender,
            &["config", "user.email", "crab@example.invalid"],
        );
        let second = commit(source.path(), "second");
        let divergent = commit(&contender, "divergent");
        let git_dir = contender.join(".git");
        assert_eq!(
            is_ancestor(
                &git_dir,
                &local_objects(&git_dir).unwrap(),
                &second,
                &divergent
            )
            .unwrap(),
            None,
            "{name}"
        );

        let store = crate::storage::store::Store::from_storage(crab_storage::Store::new(Arc::new(
            InMemory::new(),
        )));
        let router = crate::storage::StoreLayout::new(store.clone(), "repos/test".to_owned());
        let layout =
            crab_storage::StoreLayout::new(store.as_storage().clone(), "repos/test".to_owned());
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let limits = crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 16 * 1024 * 1024,
            max_frontier_bytes: 16 * 1024 * 1024,
        };
        let spec = PushSpec {
            force: false,
            src: "refs/heads/main".to_owned(),
            dst: "refs/heads/main".to_owned(),
        };
        let config = PushConfig {
            git_dir: Some(source.path().join(".git")),
            ..PushConfig::default()
        };
        let (initial, _) = run(
            &config,
            std::slice::from_ref(&spec),
            &store,
            &router,
            None,
            &[],
            None,
            None,
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(initial.all_ok(), "{name}: initial publication");
        let mut config = PushConfig {
            git_dir: Some(git_dir),
            receive_deny_non_fast_forwards: deny,
            ..PushConfig::default()
        };
        if let Some(matches) = lease {
            config.expected_refs.insert(
                "refs/heads/main".to_owned(),
                Some(if matches { second.clone() } else { first }),
            );
        }
        let spec = PushSpec { force, ..spec };
        let (result, _) = run(
            &config,
            &[spec],
            &store,
            &router,
            None,
            &[],
            None,
            None,
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(result.all_ok(), succeeds, "{name}");
        let view = crab_read::capsule_protocol::open_view(&layout, limits)
            .await
            .unwrap();
        assert_eq!(
            view.refs()["refs/heads/main"],
            if succeeds {
                divergent.clone()
            } else {
                second.clone()
            },
            "{name}: remote tip"
        );
        if succeeds {
            let visibility = view.git_visibility_index().await.unwrap();
            let refs = visibility.ref_closures();
            let closure = &refs["refs/heads/main"];
            assert!(
                closure.binary_search(&divergent).is_ok()
                    && closure.binary_search(&second).is_err(),
                "{name}: rewrite must retire old visibility"
            );
            let destination = tempfile::tempdir().unwrap();
            git(destination.path(), &["init", "--bare"]);
            crab_read::capsule_protocol::install_git_packs_from_store(
                &view,
                &layout,
                destination.path(),
                16 * 1024 * 1024,
                None,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            git(
                destination.path(),
                &["cat-file", "-e", &format!("{divergent}^{{commit}}")],
            );
            git(destination.path(), &["fsck", "--connectivity-only"]);
        }
    }
}

#[test]
fn missing_remote_tip_requests_refresh_instead_of_internal_failure() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let tip = commit(source.path(), "tip");

    assert_eq!(
        is_ancestor(
            &source.path().join(".git"),
            &local_objects(&source.path().join(".git")).unwrap(),
            &"f".repeat(40),
            &tip
        )
        .expect("missing object is a normal refresh condition"),
        None
    );
}

#[test]
fn branch_prefetch_preserves_annotated_tag_peeling() {
    let source = tempfile::tempdir().unwrap();
    let repo = source.path();
    git(repo, &["init", "--initial-branch=main"]);
    git(repo, &["config", "user.name", "Crab Test"]);
    git(repo, &["config", "user.email", "crab@example.invalid"]);
    let parent = commit(repo, "parent");
    let tip = commit(repo, "tip");
    git(repo, &["tag", "-a", "release", "-m", "release"]);
    let open = |src: &str| {
        let spec = PushSpec {
            force: false,
            src: src.to_owned(),
            dst: "refs/heads/main".to_owned(),
        };
        LocalSources::open(Some(repo.join(".git")), &[spec], true).unwrap()
    };
    let branch = open(&tip);
    assert!(branch.peeled.is_empty());
    assert!(has_direct_parent(&branch.database, &parent, &tip));
    let tag = "refs/tags/release";
    assert_eq!(open(tag).peeled[tag], tip);
}

#[test]
fn direct_parent_proves_fast_forward() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let parent = commit(source.path(), "parent");
    let child = commit(source.path(), "child");
    let git_dir = source.path().join(".git");

    let objects = local_objects(&git_dir).unwrap();
    assert!(has_direct_parent(&objects, &parent, &child));
    assert_eq!(
        is_ancestor(&git_dir, &objects, &parent, &child).unwrap(),
        Some(true)
    );

    git(source.path(), &["branch", "side", &parent]);
    git(source.path(), &["checkout", "side"]);
    std::fs::write(source.path().join("side.txt"), "side").expect("write side fixture");
    git(source.path(), &["add", "side.txt"]);
    git(source.path(), &["commit", "-m", "side"]);
    let second_parent = git(source.path(), &["rev-parse", "HEAD"]);
    git(source.path(), &["checkout", "main"]);
    git(source.path(), &["merge", "--no-ff", "--no-edit", "side"]);
    let merge = git(source.path(), &["rev-parse", "HEAD"]);

    // This side branch forked before the excluded child. Its parent must
    // not be packed as newly introduced history.
    assert_eq!(
        commit_range(&objects, &merge, &child),
        Some(BTreeSet::from([merge.clone(), second_parent.clone()]))
    );
    assert!(has_direct_parent(&objects, &child, &merge));
    assert!(has_direct_parent(&objects, &second_parent, &merge));
    assert_eq!(
        is_ancestor(&git_dir, &objects, &second_parent, &merge).unwrap(),
        Some(true)
    );
}

#[test]
fn merge_ranges_match_git_across_nested_and_distant_forks() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Writer"]);
    git(repo, &["config", "user.email", "writer@example.invalid"]);
    let root = commit(repo, "root");
    let tree = git(repo, &["rev-parse", "HEAD^{tree}"]);
    let child =
        |first: &str, name: &str| git(repo, &["commit-tree", &tree, "-p", first, "-m", name]);
    let merge = |first: &str, side: &str| {
        git(
            repo,
            &["commit-tree", &tree, "-p", first, "-p", side, "-m", "merge"],
        )
    };
    let shared = child(&root, "once");
    let old = merge(&child(&root, "main"), &shared);
    // An older merge already published the first commit of this side branch.
    let tip = merge(&old, &child(&shared, "twice"));
    // A first-parent shortcut would omit the nested second parent's objects.
    let nested = merge(&old, &merge(&shared, &child(&root, "nested")));
    let distant = (0..17).fold(old.clone(), |base, _| child(&base, "next"));
    let late = merge(&distant, &shared);
    let database = local_objects(&repo.join(".git")).unwrap();
    for (to, from) in [(&tip, &old), (&nested, &old), (&late, &distant)] {
        assert_eq!(
            commit_range(&database, to, from),
            Some(rev_list(repo, to, from))
        );
    }
}

#[test]
fn direct_parent_uses_physical_history_despite_local_overrides() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let root = commit(source.path(), "root");
    let parent = commit(source.path(), "parent");
    let child = commit(source.path(), "child");
    git(source.path(), &["replace", &child, &root]);
    let git_dir = source.path().join(".git");
    std::fs::write(git_dir.join("shallow"), format!("{child}\n")).unwrap();
    std::fs::write(git_dir.join("info/grafts"), format!("{child} {root}\n")).unwrap();

    let objects = local_objects(&git_dir).unwrap();
    assert!(has_direct_parent(&objects, &parent, &child));
    assert!(!has_direct_parent(&objects, &root, &child));
}

#[test]
fn direct_parent_requires_authenticated_commit_bodies() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let parent = commit(source.path(), "parent");
    let child = commit(source.path(), "child");
    let tree = git(source.path(), &["rev-parse", "HEAD^{tree}"]);
    let other = git(
        source.path(),
        &["commit-tree", &tree, "-p", &parent, "-m", "other"],
    );
    let git_dir = source.path().join(".git");
    let loose = |oid: &str| git_dir.join("objects").join(&oid[..2]).join(&oid[2..]);
    std::fs::remove_file(loose(&child)).unwrap();
    std::fs::copy(loose(&other), loose(&child)).unwrap();

    let objects = local_objects(&git_dir).unwrap();
    assert!(!has_direct_parent(&objects, &parent, &child));
}

#[test]
fn non_direct_ancestry_and_divergence_keep_the_git_graph_check() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let root = commit(source.path(), "root");
    git(source.path(), &["branch", "side"]);
    let main_tip = commit(source.path(), "main");
    let main_descendant = commit(source.path(), "main descendant");
    git(source.path(), &["checkout", "side"]);
    let side_tip = commit(source.path(), "side");
    let git_dir = source.path().join(".git");

    let objects = local_objects(&git_dir).unwrap();
    assert!(!has_direct_parent(&objects, &root, &main_descendant));
    assert_eq!(
        is_ancestor(&git_dir, &objects, &root, &main_descendant).unwrap(),
        Some(true)
    );
    assert!(!has_direct_parent(&objects, &main_tip, &side_tip));
    assert_eq!(
        is_ancestor(&git_dir, &objects, &main_tip, &side_tip).unwrap(),
        Some(false)
    );
}

#[test]
fn generated_object_inventory_preserves_order_and_physical_pointer_bytes() {
    let source = tempfile::tempdir().unwrap();
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let pointer = crab_types::pointer::Pointer {
        file_hash: [7; 32],
        size: 1234,
        shard_hint: Some([8; 32]),
    };
    std::fs::write(source.path().join("pointer"), pointer.serialize()).unwrap();
    let mut large = vec![b'x'; 1024 * 1024];
    std::fs::write(source.path().join("large"), &large).unwrap();
    for file in 0..50 {
        std::fs::write(
            source.path().join(format!("file{file:02}")),
            format!("{file}\n"),
        )
        .unwrap();
    }
    git(source.path(), &["add", "."]);
    git(source.path(), &["commit", "-m", "inventory"]);
    // A second version makes the pack store the large blob and root tree as deltas.
    large.push(b'y');
    std::fs::write(source.path().join("large"), &large).unwrap();
    std::fs::write(source.path().join("file00"), "changed\n").unwrap();
    git(source.path(), &["commit", "-am", "delta"]);
    let oid = |spec| {
        gix_hash::ObjectId::from_hex(git(source.path(), &["rev-parse", spec]).as_bytes()).unwrap()
    };
    let pointer_oid = oid("HEAD:pointer");
    let large_oid = oid("HEAD:large");
    let ids = [
        oid("HEAD"),
        oid("HEAD^"),
        large_oid,
        oid("HEAD^:large"),
        oid("HEAD^{tree}"),
        oid("HEAD^^{tree}"),
        pointer_oid,
    ];
    git(
        source.path(),
        &["replace", &pointer_oid.to_string(), &large_oid.to_string()],
    );
    // Packs carry physical bytes: the replacement must not reach inspection.
    let (installed, entries) = generated_pack(source.path(), &ids);
    let inventory = inspect_generated_objects(&installed, &entries, &BTreeMap::new()).unwrap();
    let kind = |oid: &gix_hash::ObjectId| {
        let kind = git(
            source.path(),
            &["--no-replace-objects", "cat-file", "-t", &oid.to_string()],
        );
        gix_object::Kind::from_bytes(kind.as_bytes()).unwrap()
    };
    assert_eq!(
        (inventory.kinds, inventory.pointers),
        (
            entries.iter().map(|(oid, _)| kind(oid)).collect::<Vec<_>>(),
            vec![pointer]
        )
    );
}

#[test]
fn generated_objects_follow_the_receive_object_rules() {
    let source = tempfile::tempdir().unwrap();
    git(source.path(), &["init", "--initial-branch=main"]);
    let literal = |kind: &str, body: &[u8]| {
        std::fs::write(source.path().join("literal"), body).unwrap();
        let oid = git(
            source.path(),
            &["hash-object", "-w", "--literally", "-t", kind, "literal"],
        );
        gix_hash::ObjectId::from_hex(oid.as_bytes()).unwrap()
    };
    let tree = |entries: &[(&str, gix_hash::ObjectId)]| {
        let mut body = Vec::new();
        for (entry, oid) in entries {
            body.extend_from_slice(entry.as_bytes());
            body.push(0);
            body.extend_from_slice(oid.as_bytes());
        }
        literal("tree", &body)
    };
    let blob = literal("blob", b"file\n");
    let directory = tree(&[("100644 file", blob)]);
    // Early Git wrote zero-padded tree modes; redis's history still has them.
    let legacy = tree(&[("100644 README", blob), ("040000 src", directory)]);
    let unsorted = tree(&[("100644 b", blob), ("100644 a", blob)]);
    let anonymous = literal(
        "commit",
        format!(
            "tree {directory}\ncommitter Test <test@example.invalid> 1700000000 +0000\n\nno author\n"
        )
        .as_bytes(),
    );
    let outcome = |oid| {
        let (installed, entries) = generated_pack(source.path(), &[oid]);
        match inspect_generated_objects(&installed, &entries, &BTreeMap::new()) {
            Ok(_) => "accepted".to_owned(),
            Err(CrabError::PushMalformedObject { kind, .. }) => format!("rejected {kind}"),
            Err(error) => format!("failed: {error}"),
        }
    };

    assert_eq!(
        [legacy, unsorted, anonymous].map(outcome),
        ["accepted", "rejected tree", "rejected commit"]
    );
}

#[test]
fn new_ref_visibility_is_self_contained() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let tip = commit(source.path(), "tip");
    let ref_name = "refs/heads/feature";
    let edits = [crab_metadata::capsule_protocol::CapsuleRefEdit::new(
        ref_name,
        None,
        Some(tip.clone()),
        None,
    )];

    let visibility = prepare_visibility_delta(
        &source.path().join(".git"),
        &edits,
        &BTreeSet::new(),
        None,
        &CancellationToken::new(),
    )
    .expect("prepare Git visibility")
    .expect("new ref has visibility evidence");
    let evidence = visibility
        .edits()
        .get(ref_name)
        .expect("feature visibility evidence");

    assert!(evidence.replaces);
    assert_eq!(evidence.old_oid, None);
    assert!(evidence.added.binary_search(&tip).is_ok());
}

#[tokio::test]
async fn exact_pack_lfs_absence_matches_range_discovery() {
    let pointer = |url, size, extensions: &str| {
        format!(
            "version {url}\n{extensions}oid sha256:{}\nsize {size}\n",
            "7".repeat(64)
        )
        .into_bytes()
    };
    let canonical = pointer(crab_git::lfs_pointer::LFS_VERSION_URL, 42, "");
    let mut longest = canonical.clone();
    longest.resize(crab_git::lfs_pointer::MAX_LFS_POINTER_SIZE - 1, b'\n');
    let mut cutoff = longest.clone();
    cutoff.push(b'\n');
    let extension = format!("ext-0-compress sha256:{}\n", "8".repeat(64));
    let cases = [
        ("ordinary", b"ordinary bytes\n".to_vec(), true),
        ("empty", Vec::new(), true),
        ("canonical", canonical, false),
        (
            "legacy-media",
            pointer("http://git-media.io/v/2", 42, ""),
            false,
        ),
        (
            "legacy-hawser",
            pointer("https://hawser.github.com/spec/v1", 42, ""),
            false,
        ),
        (
            "extension",
            pointer(crab_git::lfs_pointer::LFS_VERSION_URL, 42, &extension),
            false,
        ),
        ("largest-discoverable", longest, false),
        ("discovery-size-cutoff", cutoff, true),
        (
            "empty-lfs",
            pointer(crab_git::lfs_pointer::LFS_VERSION_URL, 0, ""),
            true,
        ),
    ];
    for (label, body, empty) in cases {
        let source = tempfile::tempdir().unwrap();
        git(source.path(), &["init", "--initial-branch=main"]);
        git(source.path(), &["config", "user.name", "Crab Test"]);
        git(
            source.path(),
            &["config", "user.email", "crab@example.invalid"],
        );
        let old = commit(source.path(), "base");
        std::fs::write(source.path().join("candidate"), body).unwrap();
        git(source.path(), &["add", "candidate"]);
        let tip = commit(source.path(), label);
        let git_dir = source.path().join(".git");
        if label == "canonical" {
            let original = git(source.path(), &["rev-parse", "HEAD:candidate"]);
            let replacement = git(source.path(), &["rev-parse", "HEAD:tracked.txt"]);
            git(source.path(), &["replace", &original, &replacement]);
        }
        let remote_refs = BTreeMap::from([("refs/heads/main".to_owned(), old.clone())]);
        let excluded = pack_exclusions(&local_objects(&git_dir).unwrap(), &remote_refs, false);
        let prepared = prepare_git_packs(
            &git_dir,
            &remote_refs,
            excluded.as_deref(),
            &[RefUpdate {
                ref_name: "refs/heads/main".to_owned(),
                old_sha: Some(old.clone()),
                new_sha: tip.clone(),
                force: false,
            }],
            16 * 1024 * 1024,
            &BTreeMap::new(),
        )
        .await
        .unwrap();
        let discovered = crate::lfs::discovery::collect_pointers_from_range_in(
            &git_dir,
            &[tip],
            &[old],
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(
            (prepared.lfs_delta_empty, discovered.is_empty()),
            (empty, empty),
            "{label}"
        );
    }
}

#[tokio::test]
async fn fast_forward_visibility_reuses_proven_ancestry_for_empty_removals() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let old_oid = commit(source.path(), "first");
    let new_oid = commit(source.path(), "second");
    let git_dir = source.path().join(".git");
    let ref_name = "refs/heads/main";
    let edits = [crab_metadata::capsule_protocol::CapsuleRefEdit::new(
        ref_name,
        Some(old_oid.clone()),
        Some(new_oid.clone()),
        None,
    )];
    let fast_forward_refs = BTreeSet::from([ref_name.to_owned()]);
    let remote_refs = BTreeMap::from([(ref_name.to_owned(), old_oid.clone())]);
    let updates = [RefUpdate {
        ref_name: ref_name.to_owned(),
        old_sha: Some(old_oid.clone()),
        new_sha: new_oid.clone(),
        force: false,
    }];
    let excluded = pack_exclusions(&local_objects(&git_dir).unwrap(), &remote_refs, false);
    let prepared = prepare_git_packs(
        &git_dir,
        &remote_refs,
        excluded.as_deref(),
        &updates,
        16 * 1024 * 1024,
        &BTreeMap::new(),
    )
    .await
    .expect("prepare incremental Git pack");
    assert!(prepared.lfs_delta_empty);
    let mut forced = updates.clone();
    forced[0].force = true;
    let mut created = updates.clone();
    created[0].old_sha = None;
    let multi = [updates[0].clone(), updates[0].clone()];
    for (scope, full_graph) in [
        (forced.as_slice(), false),
        (created.as_slice(), false),
        (multi.as_slice(), false),
        (updates.as_slice(), true),
    ] {
        let excluded = pack_exclusions(&local_objects(&git_dir).unwrap(), &remote_refs, full_graph);
        let unproven = prepare_git_packs(
            &git_dir,
            &remote_refs,
            excluded.as_deref(),
            scope,
            16 * 1024 * 1024,
            &BTreeMap::new(),
        )
        .await
        .unwrap();
        assert!(!unproven.lfs_delta_empty);
    }
    let pack_objects = prepared
        .visibility_objects
        .as_deref()
        .expect("single-ref pack is an exact visibility delta");
    let visibility = prepare_visibility_delta(
        &git_dir,
        &edits,
        &fast_forward_refs,
        Some(pack_objects),
        &CancellationToken::new(),
    )
    .expect("prepare fast-forward visibility")
    .expect("existing ref has visibility evidence");
    let evidence = visibility
        .edits()
        .get(ref_name)
        .expect("main visibility evidence");
    let expected_added = super::super::push::enumerate_visibility_difference(
        &git_dir,
        &new_oid,
        Some(&old_oid),
        usize::try_from(crab_metadata::git_visibility::MAX_GIT_VISIBILITY_OBJECTS)
            .expect("visibility limit fits usize"),
    )
    .expect("enumerate newly reachable objects")
    .expect("visibility is below its limit")
    .into_iter()
    .collect::<BTreeSet<_>>();

    assert_eq!(evidence.old_oid.as_deref(), Some(old_oid.as_str()));
    assert_eq!(evidence.new_oid, new_oid);
    assert_eq!(
        evidence.added.iter().cloned().collect::<BTreeSet<_>>(),
        expected_added
    );
    assert_eq!(
        pack_objects
            .iter()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>(),
        expected_added
    );
    assert!(evidence.removed.is_empty());
    evidence.validate().expect("visibility edit remains valid");
}

#[tokio::test]
async fn sibling_ref_objects_are_not_used_as_a_fast_forward_visibility_delta() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let old_oid = commit(source.path(), "root");
    git(source.path(), &["branch", "side"]);
    git(source.path(), &["checkout", "side"]);
    git(source.path(), &["commit", "--allow-empty", "-m", "side"]);
    let side_oid = git(source.path(), &["rev-parse", "HEAD"]);
    git(source.path(), &["checkout", "main"]);
    commit(source.path(), "main");
    git(source.path(), &["merge", "--no-ff", "--no-edit", "side"]);
    let new_oid = git(source.path(), &["rev-parse", "HEAD"]);
    let git_dir = source.path().join(".git");
    let ref_name = "refs/heads/main";
    let remote_refs = BTreeMap::from([
        (ref_name.to_owned(), old_oid.clone()),
        ("refs/heads/side".to_owned(), side_oid.clone()),
    ]);
    let updates = [RefUpdate {
        ref_name: ref_name.to_owned(),
        old_sha: Some(old_oid.clone()),
        new_sha: new_oid.clone(),
        force: false,
    }];

    let excluded = pack_exclusions(&local_objects(&git_dir).unwrap(), &remote_refs, false);
    let prepared = prepare_git_packs(
        &git_dir,
        &remote_refs,
        excluded.as_deref(),
        &updates,
        16 * 1024 * 1024,
        &BTreeMap::new(),
    )
    .await
    .expect("prepare incremental Git pack");
    assert!(prepared.visibility_objects.is_none());
    assert!(!prepared.lfs_delta_empty);

    let edits = [crab_metadata::capsule_protocol::CapsuleRefEdit::new(
        ref_name,
        Some(old_oid),
        Some(new_oid.clone()),
        None,
    )];
    let fast_forward_refs = BTreeSet::from([ref_name.to_owned()]);
    let visibility = prepare_visibility_delta(
        &git_dir,
        &edits,
        &fast_forward_refs,
        None,
        &CancellationToken::new(),
    )
    .expect("prepare full fast-forward visibility")
    .expect("existing ref has visibility evidence");
    let evidence = visibility
        .edits()
        .get(ref_name)
        .expect("main visibility evidence");

    assert!(evidence.added.binary_search(&side_oid).is_ok());
    assert_eq!(evidence.new_oid, new_oid);
    assert!(evidence.removed.is_empty());
}

#[test]
fn force_rewrite_visibility_preserves_complete_history() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let first = commit(source.path(), "A");
    let second = commit(source.path(), "B");
    let third = commit(source.path(), "A");
    git(source.path(), &["checkout", "--detach", &second]);
    let sibling = commit(source.path(), "C");
    git(source.path(), &["checkout", "--detach", &first]);
    commit(source.path(), "B");
    git(source.path(), &["commit", "--amend", "-m", "replacement B"]);
    let replacement = commit(source.path(), "C");
    let directory = source.path().join(".git");

    for (old, new) in [(&third, &sibling), (&second, &replacement)] {
        let closure = |tip: &str| {
            git(
                source.path(),
                &["rev-list", "--objects", "--no-object-names", tip],
            )
            .lines()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
        };
        let prior = closure(old);
        let expected = closure(new);
        for refs in [1, 2] {
            let edits = ["refs/heads/main", "refs/heads/side"][..refs]
                .iter()
                .map(|name| {
                    crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                        *name,
                        Some(old.clone()),
                        Some(new.clone()),
                        None,
                    )
                })
                .collect::<Vec<_>>();
            let visibility = prepare_visibility_delta(
                &directory,
                &edits,
                &BTreeSet::new(),
                None,
                &CancellationToken::new(),
            )
            .expect("prepare valid forced rewrite")
            .expect("forced rewrite has visibility evidence");
            for evidence in visibility.edits().values() {
                assert_eq!(
                    evidence
                        .apply(Some(&prior))
                        .expect("apply rewrite evidence"),
                    expected,
                    "old={old}, new={new}, refs={refs}"
                );
            }
        }
    }
}

#[test]
fn rewinding_ref_preserves_ancestor_visibility() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let new_oid = commit(source.path(), "first");
    let old_oid = commit(source.path(), "second");
    let git_dir = source.path().join(".git");
    let ref_name = "refs/heads/main";
    let edits = [crab_metadata::capsule_protocol::CapsuleRefEdit::new(
        ref_name,
        Some(old_oid.clone()),
        Some(new_oid.clone()),
        None,
    )];
    let visibility = prepare_visibility_delta(
        &git_dir,
        &edits,
        &BTreeSet::new(),
        None,
        &CancellationToken::new(),
    )
    .expect("prepare non-fast-forward visibility")
    .expect("existing ref has visibility evidence");
    let evidence = visibility
        .edits()
        .get(ref_name)
        .expect("main visibility evidence");
    let expected = git(
        source.path(),
        &["rev-list", "--objects", "--no-object-names", &new_oid],
    )
    .lines()
    .map(str::to_owned)
    .collect::<BTreeSet<_>>()
    .into_iter()
    .collect::<Vec<_>>();
    assert_eq!(
        evidence
            .apply(None)
            .expect("apply complete rewrite evidence"),
        expected
    );
}

#[tokio::test]
async fn full_graph_pack_contains_more_history_than_incremental_pack() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "-b", "main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let first = commit(source.path(), "first");
    let second = commit(source.path(), "second");
    let git_dir = source.path().join(".git");
    let remote_refs = BTreeMap::from([("refs/heads/main".to_owned(), first.clone())]);
    let updates = [RefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_sha: Some(first),
        new_sha: second,
        force: false,
    }];

    let excluded = pack_exclusions(&local_objects(&git_dir).unwrap(), &remote_refs, false);
    let incremental = prepare_git_packs(
        &git_dir,
        &remote_refs,
        excluded.as_deref(),
        &updates,
        16 * 1024 * 1024,
        &BTreeMap::new(),
    )
    .await
    .expect("prepare incremental pack");
    let full = prepare_git_packs(
        &git_dir,
        &remote_refs,
        None,
        &updates,
        16 * 1024 * 1024,
        &BTreeMap::new(),
    )
    .await
    .expect("prepare full graph pack");
    let incremental_bytes = incremental
        .packs
        .iter()
        .map(crab_metadata::capsule_protocol::CapsuleGitPack::pack_size)
        .sum::<u64>();
    let full_bytes = full
        .packs
        .iter()
        .map(crab_metadata::capsule_protocol::CapsuleGitPack::pack_size)
        .sum::<u64>();

    assert!(full_bytes > incremental_bytes);
}

#[tokio::test]
async fn capsule_push_publishes_reachable_lfs_dependencies() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "-b", "main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let content = b"capsule LFS dependency".to_vec();
    let pointer = crab_git::lfs_pointer::LfsPointer {
        oid: Sha256::digest(&content).into(),
        size: content.len() as u64,
        extensions: Vec::new(),
    };
    std::fs::write(source.path().join("asset.bin"), pointer.serialize())
        .expect("write LFS pointer");
    git(source.path(), &["add", "asset.bin"]);
    git(source.path(), &["commit", "-m", "LFS dependency"]);
    let lfs_dir = crate::lfs::config::LfsConfig::resolve_storage_dir(source.path())
        .expect("resolve local LFS store");
    crate::lfs::cache::install_bytes(&lfs_dir, &pointer.oid, pointer.size, &content)
        .expect("install local LFS object");

    let store = crate::storage::store::Store::new(Arc::new(InMemory::new()));
    let router = crate::storage::StoreLayout::new(store.clone(), "repos/lfs".to_owned());
    let layout = crab_storage::StoreLayout::new(store.as_storage().clone(), "repos/lfs".to_owned());
    let root =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .expect("initialize root");
    let view = crab_read::capsule_protocol::open_view_from_root(
        &layout,
        root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 16 * 1024 * 1024,
            max_frontier_bytes: 16 * 1024 * 1024,
        },
    )
    .await
    .expect("open initial view");
    let config = PushConfig {
        git_dir: Some(source.path().join(".git")),
        ..PushConfig::default()
    };

    let (result, _) = run(
        &config,
        &[PushSpec {
            force: false,
            src: "refs/heads/main".to_owned(),
            dst: "refs/heads/main".to_owned(),
        }],
        &store,
        &router,
        Some(view.into()),
        &[],
        None,
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("publish capsule ref and LFS dependency");

    assert!(result.all_ok());
    let remote = crab_lfs::LfsObjectStore::new(store.as_storage().clone(), "repos/lfs");
    assert_eq!(
        remote
            .verify(&pointer.oid)
            .await
            .expect("verify remote LFS"),
        Bytes::from(content)
    );
}

#[tokio::test]
async fn advertised_sibling_dependencies_survive_ref_deletion_and_checkpoint() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    for lfs in [false, true] {
        let source = tempfile::tempdir().unwrap();
        git(source.path(), &["init", "-b", "main"]);
        git(source.path(), &["config", "user.name", "Crab Test"]);
        git(
            source.path(),
            &["config", "user.email", "crab@example.invalid"],
        );
        commit(source.path(), "root");
        git(source.path(), &["checkout", "-b", "side"]);
        let content = b"newly visible sibling asset\n".to_vec();
        let pointer = crab_git::lfs_pointer::LfsPointer {
            oid: Sha256::digest(&content).into(),
            size: content.len() as u64,
            extensions: Vec::new(),
        };
        let blob = if lfs {
            pointer.serialize()
        } else {
            content.clone()
        };
        std::fs::write(source.path().join("asset.bin"), &blob).unwrap();
        git(source.path(), &["add", "asset.bin"]);
        git(source.path(), &["commit", "-m", "sibling asset"]);
        let tip = git(source.path(), &["rev-parse", "HEAD"]);
        if lfs {
            let storage =
                crate::lfs::config::LfsConfig::resolve_storage_dir(source.path()).unwrap();
            crate::lfs::cache::install_bytes(&storage, &pointer.oid, pointer.size, &content)
                .unwrap();
        }
        let store = crate::storage::store::Store::new(Arc::new(InMemory::new()));
        let router = crate::storage::StoreLayout::new(store.clone(), "repos/sibling".to_owned());
        let layout =
            crab_storage::StoreLayout::new(store.as_storage().clone(), "repos/sibling".to_owned());
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let config = PushConfig {
            git_dir: Some(source.path().join(".git")),
            ..PushConfig::default()
        };
        let cancel = CancellationToken::new();
        let publish = async |spec: PushSpec, advertised| {
            let (result, _) = run(
                &config,
                &[spec],
                &store,
                &router,
                advertised,
                &[],
                None,
                None,
                None,
                &cancel,
            )
            .await
            .unwrap();
            assert!(result.all_ok());
        };
        for name in ["refs/heads/main", "refs/heads/side"] {
            let spec = PushSpec {
                force: false,
                src: name.to_owned(),
                dst: name.to_owned(),
            };
            publish(spec, None).await;
        }
        if lfs {
            // An advertised sibling does not prove its out-of-band payload is
            // still present. Newly visible pointers retain publication admission.
            let path =
                crab_lfs::LfsObjectStore::object_path_for_prefix("repos/sibling", &pointer.oid);
            store.as_storage().delete(&path).await.unwrap();
        }
        git(source.path(), &["checkout", "main"]);
        git(source.path(), &["merge", "--ff-only", "side"]);
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        let advertised = crab_read::capsule_protocol::open_ref_view_from_root(&layout, root)
            .await
            .unwrap();
        let spec = PushSpec {
            force: false,
            src: "refs/heads/main".to_owned(),
            dst: "refs/heads/main".to_owned(),
        };
        publish(spec, Some(advertised)).await;
        let deletion = PushSpec {
            force: false,
            src: String::new(),
            dst: "refs/heads/side".to_owned(),
        };
        publish(deletion, None).await;
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        crate::cmd::repack::run_repack_from_root(&store, "repos/sibling", root, false, &cancel)
            .await
            .unwrap();
        let limits = crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 16 * 1024 * 1024,
            max_frontier_bytes: 16 * 1024 * 1024,
        };
        let view = crab_read::capsule_protocol::open_view(&layout, limits)
            .await
            .unwrap();
        assert_eq!(view.refs().get("refs/heads/main"), Some(&tip));
        assert!(!view.refs().contains_key("refs/heads/side"));
        let consumer = tempfile::tempdir().unwrap();
        git(consumer.path(), &["init", "--bare"]);
        crab_read::capsule_protocol::install_git_packs_from_store(
            &view,
            &layout,
            consumer.path(),
            16 * 1024 * 1024,
            None,
            &cancel,
        )
        .await
        .unwrap();
        let actual = Command::new("git")
            .arg("-C")
            .arg(consumer.path())
            .args(["cat-file", "blob", &format!("{tip}:asset.bin")])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .output()
            .unwrap();
        assert!(actual.status.success());
        assert_eq!(actual.stdout, blob);
        git(consumer.path(), &["fsck", "--full", "--strict"]);
        if lfs {
            let remote = crab_lfs::LfsObjectStore::new(store.as_storage().clone(), "repos/sibling");
            assert_eq!(
                remote.verify(&pointer.oid).await.unwrap(),
                Bytes::from(content)
            );
        }
    }
}

// The long round trips also drive staging, repack and GC. Poll each push on
// its own worker stack and join before inspecting store traffic or admission.
async fn push_main(
    config: &PushConfig,
    router: &crate::storage::StoreLayout,
    advertised: Option<crab_read::capsule_protocol::CapsuleRefView>,
    staging: Option<&Arc<StagingAreaReadOnly>>,
    cancel: &CancellationToken,
) -> Result<(
    PushResult,
    Option<crab_read::capsule_protocol::CapsuleRefView>,
)> {
    let config = config.clone();
    let router = router.clone();
    let staging = staging.cloned();
    let cancel = cancel.clone();
    tokio::spawn(async move {
        let spec = PushSpec {
            force: false,
            src: "refs/heads/main".to_owned(),
            dst: "refs/heads/main".to_owned(),
        };
        run(
            &config,
            &[spec],
            router.store(),
            &router,
            advertised,
            &[],
            staging.as_ref(),
            None,
            None,
            &cancel,
        )
        .await
    })
    .await
    .expect("join push")
}

#[tokio::test(flavor = "multi_thread")]
async fn real_git_incremental_push_round_trips_with_bounded_requests() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "-b", "main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let first = commit(source.path(), "first");

    let observer = Arc::new(RecordingObserver::default());
    let backend = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(InMemory::new()),
    ));
    let storage = crab_storage::Store::new(backend.clone())
        .with_storage_observer(Arc::clone(&observer) as Arc<dyn StorageObserver>);
    let store = crate::storage::store::Store::from_storage(storage);
    let router = crate::storage::StoreLayout::new(store.clone(), "repos/test".to_owned());
    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), "repos/test".to_owned());
    let root =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .expect("initialize root");
    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: 16 * 1024 * 1024,
        max_frontier_bytes: 16 * 1024 * 1024,
    };
    // Each cold read must capture a fresh view. Share the construction site
    // so debug builds don't reserve a large future per read on the test stack.
    let open_view = || Box::pin(crab_read::capsule_protocol::open_view(&layout, limits));
    let initial_view = crab_read::capsule_protocol::open_view_from_root(&layout, root, limits)
        .await
        .expect("open initial view");
    let mut config = PushConfig {
        git_dir: Some(source.path().join(".git")),
        ..PushConfig::default()
    };

    // Keep the Git budget independent of the repository claim. The coordination
    // tests measure its 4 GETs, 2 HEADs and 4 PUTs. First use also creates
    // control, eight ledgers and publishes readiness.
    const CLAIM: usize = 4 + 2 + 4;
    const INITIALIZE: usize = 1 + 8 + 1;
    let check_claim = || {
        let reads = backend
            .requests()
            .into_iter()
            .filter(|request| {
                request
                    .location
                    .starts_with("repos/test/locks/internal/gc-fence/")
            })
            .count();
        assert_eq!(reads, 6);
        backend.reset();
    };
    backend.reset();
    let before_first = observer.count();
    let (result, committed) = push_main(
        &config,
        &router,
        Some(initial_view.into()),
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("first push");
    assert!(result.all_ok());
    assert!(committed.is_none());
    check_claim();
    let first_requests = observer.count() - before_first - CLAIM - INITIALIZE;
    assert!(
        first_requests <= 20,
        "first push used {first_requests} requests"
    );
    let committed = open_view().await.expect("open committed first push");
    assert_eq!(committed.refs()["refs/heads/main"], first);

    let destination = tempfile::tempdir().expect("destination repository");
    git(destination.path(), &["init", "--bare"]);
    let view = open_view().await.expect("open first generation");
    crab_read::capsule_protocol::install_git_packs(&view, destination.path(), 16 * 1024 * 1024)
        .await
        .expect("install first pack");
    git(
        destination.path(),
        &["cat-file", "-e", &format!("{first}^{{commit}}")],
    );

    let second = commit(source.path(), "second");
    config
        .expected_refs
        .insert("refs/heads/main".to_owned(), Some(first.clone()));
    backend.reset();
    let (result, committed) = push_main(&config, &router, None, None, &CancellationToken::new())
        .await
        .expect("incremental push");
    assert!(result.all_ok());
    assert!(committed.is_none());
    // Count below the storage facade so direct admission, cleanup and any
    // clock probes cannot silently escape the ordinary push budget.
    assert_eq!(backend.request_count(), 8, "{:?}", backend.requests());
    let committed = open_view().await.expect("open committed second push");
    assert_eq!(committed.refs()["refs/heads/main"], second);
    assert_eq!(committed.capsules().len(), 2);

    let before_repack = observer.count();
    // Repack and GC each capture a full repository view. Keep their futures
    // off the push fixture's stack on native debug test runners.
    let repack = Box::pin(crate::cmd::repack::run_repack_from_root(
        &store,
        "repos/test",
        committed.root_snapshot().clone(),
        false,
        &CancellationToken::new(),
    ))
    .await
    .expect("checkpoint repack");
    assert_eq!(repack.packs_before, 2);
    assert_eq!(repack.packs_after, 1);
    assert!(repack.bytes_read > 0);
    assert_eq!(repack.bytes_read, repack.bytes_before);
    assert!(repack.bytes_written > 0);
    assert_eq!(repack.bytes_written, repack.bytes_after);
    let repack_requests = observer.count() - before_repack;
    let repack_operations = observer.observations.lock().expect("observer lock")[before_repack..]
        .iter()
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    let checkpoint_root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .expect("checkpoint root");
    assert!(checkpoint_root.record().root().checkpoint().is_some());
    assert!(
        checkpoint_root
            .record()
            .root()
            .capsule_frontier()
            .is_empty()
    );
    let checkpoint_view =
        crab_read::capsule_protocol::open_view_from_root(&layout, checkpoint_root, limits)
            .await
            .expect("open checkpoint view");
    assert!(checkpoint_view.layered_checkpoint().is_some());
    assert_eq!(checkpoint_view.refs(), committed.refs());

    let third = commit(source.path(), "third");
    config
        .expected_refs
        .insert("refs/heads/main".to_owned(), Some(second.clone()));
    let (result, _) = push_main(
        &config,
        &router,
        Some(checkpoint_view.into()),
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("post-checkpoint push");
    assert!(result.all_ok());

    let fresh = tempfile::tempdir().expect("fresh clone target");
    git(fresh.path(), &["init", "--bare"]);
    let view = open_view().await.expect("open checkpoint and delta");
    assert!(view.layered_checkpoint().is_some());
    assert_eq!(view.capsules().len(), 1);
    crab_read::capsule_protocol::install_git_packs_from_store(
        &view,
        &layout,
        fresh.path(),
        16 * 1024 * 1024,
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("install checkpoint and delta");
    git(
        fresh.path(),
        &["cat-file", "-e", &format!("{third}^{{commit}}")],
    );

    let orphan = layout.capsule_path(&"f".repeat(64));
    store
        .put(&orphan, Bytes::from_static(b"unreachable capsule"))
        .await
        .expect("write GC orphan");
    let gc = Box::pin(crate::cmd::gc::run_repo_remote_gc(
        &crate::cmd::gc::GcArgs {
            force: true,
            yes: true,
            ..crate::cmd::gc::GcArgs::default()
        },
        &store,
        &router,
        &std::collections::HashSet::new(),
        &CancellationToken::new(),
        std::time::Duration::ZERO,
        None,
    ))
    .await
    .expect("capsule-protocol GC");
    assert_eq!(gc.packs_deleted, 0);
    store
        .head(&orphan)
        .await
        .expect("capsule GC preserves immutable-object grace even when forced");
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .expect("root after GC");
    assert!(root.record().root().gc_fence().is_none());
    open_view()
        .await
        .expect("GC preserves every referenced checkpoint and capsule");
    assert!(
        repack_requests <= 12,
        "repack used {repack_requests} requests: {repack_operations:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn xet_push_defers_checkpointing_and_releases_admission() {
    use crab_staging::stream::{StreamStageProgress, stage_reader_streaming};

    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let source = tempfile::tempdir().unwrap();
    git(source.path(), &["init", "-b", "main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let store = crate::storage::store::Store::from_storage(crab_storage::Store::new(Arc::new(
        InMemory::new(),
    )));
    let router = crate::storage::StoreLayout::new(store.clone(), "repos/checkpoint".to_owned());
    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let config = PushConfig {
        git_dir: Some(source.path().join(".git")),
        ..Default::default()
    };
    let cancel = CancellationToken::new();
    let push = async |staging: Option<&Arc<StagingAreaReadOnly>>| {
        let (result, _) = push_main(&config, &router, None, staging, &cancel)
            .await
            .unwrap();
        assert!(result.all_ok());
    };
    let stage = async |bytes: &[u8], message: &str| {
        let staging_root = source.path().join(".crab/staging");
        let staging = crab_staging::StagingArea::open(staging_root.clone())
            .await
            .unwrap();
        let staged = stage_reader_streaming(
            &mut std::io::Cursor::new(bytes),
            Path::new("model.bin"),
            &staging,
            StreamStageProgress::default(),
            &cancel,
        )
        .await
        .unwrap();
        staging
            .delegate_publication(&[(&staged.batch_id, Path::new("model.bin"))])
            .unwrap();
        let pointer = crab_types::pointer::Pointer {
            file_hash: staged.file_hash,
            size: staged.size,
            shard_hint: None,
        };
        std::fs::write(source.path().join("model.bin"), pointer.serialize()).unwrap();
        git(source.path(), &["add", "model.bin"]);
        git(source.path(), &["commit", "-m", message]);
        staging.close().await.unwrap();
        let staging = Arc::new(StagingAreaReadOnly::open(staging_root).await.unwrap());
        (pointer, staging)
    };
    for index in 0..32 {
        commit(source.path(), &format!("version {index}"));
        push(None).await;
    }
    let before = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    assert!(before.record().root().checkpoint().is_none());
    let (pointer, staging) = Box::pin(stage(b"checkpoint payload", "managed payload")).await;
    push(Some(&staging)).await;
    assert!(
        crab_metadata::capsule_protocol::load_root(&layout)
            .await
            .unwrap()
            .record()
            .root()
            .checkpoint()
            .is_none(),
        "a managed push must leave the root untouched"
    );
    for index in 33..128 {
        commit(source.path(), &format!("version {index}"));
        push(None).await;
    }
    drop(staging);
    let (_, staging) = Box::pin(stage(
        b"later checkpoint payload",
        "managed payload after 128 updates",
    ))
    .await;
    let tip = git(source.path(), &["rev-parse", "HEAD"]);
    push(Some(&staging)).await;
    let pushed = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    assert_eq!(pushed.record().digest(), before.record().digest());
    let checkpoint = Box::pin(crab_remote::checkpoint::publish_capsule_checkpoint(
        &layout,
        128,
        crab_metadata::capsule_protocol::MAX_CATALOG_BYTES,
        &cancel,
    ))
    .await
    .unwrap();
    assert!(checkpoint.published);
    let after = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    assert!(after.record().root().checkpoint().is_some());
    let visible = crab_read::capsule_protocol::read_visible_refs(&layout)
        .await
        .unwrap();
    assert_eq!(visible.get("refs/heads/main"), Some(&tip));
    // Other writers can checkpoint while a push retains its admitted Git base.
    // A later head rebases onto that checkpoint; Xet discovery needs current
    // catalog authority rather than replaying it through the older Git base.
    commit(source.path(), "after checkpoint");
    push(None).await;
    let admission = crate::maintenance::GcWriterLeases::acquire(
        &store,
        layout.global_prefix(),
        layout.repo_prefix(),
        &cancel,
    )
    .await
    .unwrap();
    Box::pin(admission.run(async {
        let (delta, _) = super::super::xet_publication::prepare_delta(
            &layout,
            &before,
            &[pointer],
            None,
            None,
            None,
            4,
            true,
            None,
            &cancel,
        )
        .await?;
        assert!(delta.is_empty());
        Ok(())
    }))
    .await
    .unwrap();
    for domain in [layout.global_prefix(), layout.repo_prefix()] {
        let sweep = crab_coordination::GcFenceLease::acquire_sweep(
            layout.store().inner(),
            domain,
            std::time::Duration::from_secs(60),
        )
        .await
        .unwrap();
        sweep.release().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn capsule_push_retires_staging_only_after_confirmed_ref_publication() {
    use bstr::ByteSlice;
    use crab_staging::stream::{StreamStageProgress, stage_reader_streaming};
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    for (stale, native_intent, restored_index, cancel_after_commit) in [
        (false, false, false, false),
        (true, false, false, false),
        (false, true, false, false),
        (true, true, false, false),
        (false, true, true, false),
        (false, false, false, true),
    ] {
        let source = tempfile::tempdir().unwrap();
        git(source.path(), &["init", "-b", "main"]);
        git(source.path(), &["config", "user.name", "Crab Test"]);
        git(
            source.path(),
            &["config", "user.email", "crab@example.invalid"],
        );
        let first = commit(source.path(), "initial");
        let staging_root = source.path().join(".crab/staging");
        let staging = crab_staging::StagingArea::open(staging_root.clone())
            .await
            .unwrap();
        let staged = stage_reader_streaming(
            &mut std::io::Cursor::new(b"capsule payload"),
            Path::new("model.bin"),
            &staging,
            StreamStageProgress::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        if !native_intent {
            staging
                .delegate_publication(&[(&staged.batch_id, Path::new("model.bin"))])
                .unwrap();
        }
        let pointer = crab_types::pointer::Pointer {
            file_hash: staged.file_hash,
            size: staged.size,
            shard_hint: None,
        };
        std::fs::write(source.path().join("model.bin"), pointer.serialize()).unwrap();
        if native_intent {
            let index = gix_index::File::at_or_default(
                source.path().join(".git/index"),
                gix_hash::Kind::Sha1,
                false,
                gix_index::decode::Options::default(),
            )
            .unwrap();
            let previous_index_state =
                super::super::index::git_index_path_state(&index, b"model.bin".as_bstr());
            staging
                .create_publication_intent(&[crab_staging::PublicationIntentEntry {
                    batch_id: staged.batch_id.clone(),
                    path: "model.bin".into(),
                    expected_pointer_oid: git(source.path(), &["hash-object", "-w", "model.bin"]),
                    previous_index_state,
                }])
                .unwrap();
        }
        git(source.path(), &["add", "model.bin"]);
        git(source.path(), &["commit", "-m", "managed payload"]);
        let tip = git(source.path(), &["rev-parse", "HEAD"]);
        if restored_index {
            git(source.path(), &["read-tree", "HEAD^"]);
        }
        staging.close().await.unwrap();
        let staging = Arc::new(StagingAreaReadOnly::open(staging_root).await.unwrap());
        let hooked = Arc::new(crab_storage::test_support::CountingObjectStore::new(
            Arc::new(InMemory::new()),
        ));
        let storage = crab_storage::Store::new(hooked.clone());
        let store = crate::storage::store::Store::from_storage(storage);
        let router = crate::storage::StoreLayout::new(store.clone(), "repos/test".to_owned());
        let layout =
            crab_storage::StoreLayout::new(store.as_storage().clone(), "repos/test".to_owned());
        let root =
            crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
                .await
                .unwrap();
        let limits = crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 16 * 1024 * 1024,
            max_frontier_bytes: 16 * 1024 * 1024,
        };
        let initial = crab_read::capsule_protocol::open_view_from_root(&layout, root, limits)
            .await
            .unwrap();
        if stale {
            publish_ref_edits_with_visibility(
                &layout,
                &source.path().join(".git"),
                vec![crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                    "refs/heads/main",
                    None,
                    Some(first.clone()),
                    None,
                )],
            )
            .await;
        }
        let config = PushConfig {
            git_dir: Some(source.path().join(".git")),
            ..Default::default()
        };
        let cancel = CancellationToken::new();
        if cancel_after_commit {
            hooked.cancel_after_put(layout.capsule_ref_heads_prefix(), cancel.clone());
        }
        let (result, _) = run(
            &config,
            &[PushSpec {
                force: false,
                src: "refs/heads/main".to_owned(),
                dst: "refs/heads/main".to_owned(),
            }],
            &store,
            &router,
            Some(initial.into()),
            &[],
            Some(&staging),
            None,
            None,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(cancel.is_cancelled(), cancel_after_commit);
        if cancel_after_commit {
            for domain in [layout.global_prefix(), layout.repo_prefix()] {
                let sweep = crab_coordination::GcFenceLease::acquire_sweep(
                    layout.store().inner(),
                    domain,
                    std::time::Duration::from_secs(60),
                )
                .await
                .unwrap();
                sweep.release().await.unwrap();
            }
        }
        let health = staging.lifecycle_health().unwrap();
        let view = crab_read::capsule_protocol::open_view(&layout, limits)
            .await
            .unwrap();
        assert!(
            result.all_ok() != stale
                && view.refs().get("refs/heads/main") == Some(if stale { &first } else { &tip })
                && health.path_leases == u64::from(stale)
                && health.payloads == u64::from(stale)
                && health.open_push_snapshots == 0
                && health.committed_push_snapshots == 0
                && health.unresolved_publications == 0
                && staging.list_inflight().unwrap().is_empty(),
            "stale={stale}, native_intent={native_intent}, restored_index={restored_index}, cancel_after_commit={cancel_after_commit}, health={health:?}"
        );
    }
}

#[tokio::test]
async fn single_ref_successor_extends_committed_multi_ref_history() {
    let source = tempfile::tempdir().expect("source repository");
    git(source.path(), &["init", "-b", "main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let first = commit(source.path(), "first");
    let second = commit(source.path(), "second");
    git(source.path(), &["reset", "--hard", &first]);
    let third = commit(source.path(), "third");

    let storage = crab_storage::Store::new(Arc::new(InMemory::new()));
    let layout = crab_storage::StoreLayout::new(storage, "repos/ref-history".to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .expect("initialize root");
    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: 16 * 1024 * 1024,
        max_frontier_bytes: 16 * 1024 * 1024,
    };
    let main = "refs/heads/main";
    let sibling = &format!("refs/heads/{}", "a".repeat(40));

    for edits in [
        vec![
            crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                main,
                None,
                Some(first.clone()),
                None,
            ),
            crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                sibling,
                None,
                Some(first.clone()),
                None,
            ),
        ],
        vec![
            crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                main,
                Some(first.clone()),
                Some(second.clone()),
                None,
            ),
            crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                sibling,
                Some(first.clone()),
                Some(second.clone()),
                None,
            ),
        ],
        vec![
            crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                main,
                Some(second.clone()),
                Some(first.clone()),
                None,
            ),
            crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                sibling,
                Some(second.clone()),
                None,
                None,
            ),
        ],
    ] {
        publish_ref_edits_with_visibility(&layout, &source.path().join(".git"), edits).await;
        crab_read::capsule_protocol::open_view(&layout, limits)
            .await
            .expect("multi-ref history remains readable");
    }

    publish_ref_edits_with_visibility(
        &layout,
        &source.path().join(".git"),
        vec![crab_metadata::capsule_protocol::CapsuleRefEdit::new(
            main,
            Some(first),
            Some(third.clone()),
            None,
        )],
    )
    .await;

    let view = crab_read::capsule_protocol::open_view(&layout, limits)
        .await
        .expect("single-ref successor must preserve readable multi-ref history");
    assert_eq!(view.refs().get(main), Some(&third));
    assert!(!view.refs().contains_key(sibling));
}

mod policy;
mod range;

#[tokio::test]
async fn multi_ref_visibility_preparation_preserves_exact_shared_replacements_and_small_deltas() {
    let source = tempfile::tempdir().unwrap();
    git(source.path(), &["init", "--initial-branch=main"]);
    git(source.path(), &["config", "user.name", "Crab Test"]);
    git(
        source.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    let old = commit(source.path(), "first");
    let new = commit(source.path(), "second");
    let directory = source.path().join(".git");
    let edits = vec![
        crab_metadata::capsule_protocol::CapsuleRefEdit::new(
            "refs/heads/main",
            Some(old.clone()),
            Some(new.clone()),
            None,
        ),
        crab_metadata::capsule_protocol::CapsuleRefEdit::new(
            "refs/heads/new",
            None,
            Some(new.clone()),
            None,
        ),
        crab_metadata::capsule_protocol::CapsuleRefEdit::new(
            "refs/tags/old",
            None,
            Some(old.clone()),
            None,
        ),
    ];
    let delta = prepare_visibility_delta(
        &directory,
        &edits,
        &BTreeSet::from(["refs/heads/main".to_owned()]),
        None,
        &CancellationToken::new(),
    )
    .unwrap()
    .unwrap();
    for (name, tip) in [("refs/heads/new", &new), ("refs/tags/old", &old)] {
        let evidence = &delta.edits()[name];
        assert!(evidence.replaces);
        assert!(evidence.old_oid.is_none());
        let expected = git(
            source.path(),
            &["rev-list", "--objects", "--no-object-names", tip],
        )
        .lines()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
        assert_eq!(
            evidence.added.iter().cloned().collect::<BTreeSet<_>>(),
            expected
        );
    }
    let main = &delta.edits()["refs/heads/main"];
    assert!(!main.replaces);
    assert_eq!(main.old_oid.as_ref(), Some(&old));
    assert!(main.removed.is_empty());
    assert!(!main.added.contains(&old));
    assert!(main.added.contains(&new));
    let bytes = delta.encode().unwrap();
    assert!(bytes.len() < 128 * 1024 * 1024);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        prepare_visibility_delta(&directory, &edits, &BTreeSet::new(), None, &cancelled),
        Err(CrabError::Cancelled)
    ));
}

fn tag_spec(name: &str) -> PushSpec {
    PushSpec {
        force: false,
        src: format!("refs/tags/{name}"),
        dst: format!("refs/tags/{name}"),
    }
}

#[test]
fn only_independent_multi_ref_pushes_split_an_oversized_proof() {
    let specs = [tag_spec("a"), tag_spec("b")];
    let cases = [
        (PushConfig::default(), &specs[..], true),
        (PushConfig::default(), &specs[..1], false),
        (
            PushConfig {
                atomic: true,
                ..PushConfig::default()
            },
            &specs[..],
            false,
        ),
        (
            PushConfig {
                mirror_plan_id: Some("a".repeat(64)),
                ..PushConfig::default()
            },
            &specs[..],
            false,
        ),
        (
            PushConfig {
                active_active_replication: Some(active_active_replication()),
                ..PushConfig::default()
            },
            &specs[..],
            false,
        ),
    ];

    let splits = cases
        .iter()
        .map(|(config, specs, _)| splittable(config, specs))
        .collect::<Vec<_>>();

    assert_eq!(
        splits,
        cases.iter().map(|(_, _, split)| *split).collect::<Vec<_>>()
    );
}

#[test]
fn failed_batch_reports_refs_earlier_batches_published() {
    let mut committed = PushResult::empty();
    committed
        .outcomes
        .insert("refs/tags/a".to_owned(), RefPushOutcome::Ok);
    let mut nested = PushResult::empty();
    nested
        .outcomes
        .insert("refs/tags/b".to_owned(), RefPushOutcome::Ok);
    let error = CrabError::PushPartialOutcome {
        outcomes: Box::new(nested),
        source: Box::new(CrabError::Cancelled),
    };

    let CrabError::PushPartialOutcome { outcomes, .. } =
        with_unattempted(committed, &[tag_spec("b"), tag_spec("c")], error)
    else {
        panic!("a failed batch must keep per-ref outcomes");
    };

    let published = ["refs/tags/a", "refs/tags/b", "refs/tags/c"]
        .map(|name| matches!(outcomes.outcomes.get(name), Some(RefPushOutcome::Ok)));
    assert_eq!(published, [true, true, false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_reuses_only_confirmed_cas_and_cannot_overwrite_a_competing_push() {
    exercise_direct_pushes(true, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_shot_folds_verified_local_leaves_without_reusing_admission() {
    exercise_direct_pushes(false, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn branch_grant_reuses_admission_but_verifies_capsules_without_a_checksum() {
    exercise_direct_pushes(false, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_resumes_registered_grant_and_rejects_a_stale_receipt() {
    exercise_direct_pushes(true, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn resumed_stream_cannot_acknowledge_a_repeated_oid_after_restore() {
    use crab_coordination::{GcFenceLease, gc_fence::DEFAULT_GC_FENCE_TTL};
    use crab_write::capsule_protocol::{begin_restore, end_gc, initialize, open_root};

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Writer"]);
    git(repo, &["config", "user.email", "writer@example.invalid"]);
    let store = crate::storage::store::Store::new(Arc::new(InMemory::new()));
    let router = crate::storage::StoreLayout::new(store.clone(), "repos/restore".into());
    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().into());
    let dst = "refs/heads/main";
    let cfg = PushConfig {
        direct_ref_grants: true,
        git_dir: Some(repo.join(".git")),
        ..Default::default()
    };
    let cancel = CancellationToken::new();
    let spec = |message| PushSpec {
        src: commit(repo, message),
        dst: dst.into(),
        force: false,
    };
    initialize(&layout, &"1".repeat(64), dst).await.unwrap();
    for message in ["initial", "register"] {
        let (result, _) = Box::pin(run(
            &cfg,
            &[spec(message)],
            &store,
            &router,
            None,
            &[],
            None,
            None,
            None,
            &cancel,
        ))
        .await
        .unwrap();
        assert!(result.all_ok());
    }
    Box::pin(crab_remote::checkpoint::publish_capsule_checkpoint(
        &layout,
        0,
        16 << 20,
        &cancel,
    ))
    .await
    .unwrap();
    let mut pin = None;
    let next = spec("after checkpoint");
    for _ in 0..2 {
        assert!(
            stream_update(&mut pin, &cfg, &next, &router, &[], &cancel)
                .await
                .unwrap()
                .all_ok()
        );
    }
    let sweep = GcFenceLease::acquire_sweep(
        layout.store().inner(),
        layout.repo_prefix(),
        DEFAULT_GC_FENCE_TTL,
    )
    .await
    .unwrap();
    let fenced = begin_restore(
        &layout,
        open_root(&layout).await.unwrap(),
        crab_metadata::capsule_protocol::GcFence::new("f".repeat(64), 1).unwrap(),
        "e".repeat(64),
    )
    .await
    .unwrap();
    let restored = end_gc(&layout, fenced, &"f".repeat(64)).await.unwrap();
    sweep.release().await.unwrap();
    assert_ne!(restored.record().root().refs()[dst], next.src);
    let repeated = stream_update(&mut pin, &cfg, &next, &router, &[], &cancel).await;
    pin.unwrap().release().await.unwrap();
    assert!(matches!(repeated, Err(CrabError::CasConflict { path, .. })
        if path == layout.capsule_root_path().to_string()));
}

async fn exercise_direct_pushes(stream: bool, grants: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Writer"]);
    git(repo, &["config", "user.email", "writer@example.invalid"]);
    let backend = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(InMemory::new()),
    ));
    let store =
        crate::storage::store::Store::from_storage(crab_storage::Store::new(backend.clone()));
    let router = crate::storage::StoreLayout::new(store.clone(), "repos/test".into());
    let layout = crab_storage::StoreLayout::new(store.as_storage().clone(), "repos/test".into());
    let dst = "refs/heads/main";
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), dst)
        .await
        .unwrap();
    let cfg = PushConfig {
        direct_ref_grants: grants,
        git_dir: Some(repo.join(".git")),
        ..PushConfig::default()
    };
    let cancel = CancellationToken::new();
    let spec = |src| PushSpec {
        src,
        dst: dst.into(),
        force: false,
    };
    let one_shot = async |update: &PushSpec| {
        let (result, _) = run(
            &cfg,
            std::slice::from_ref(update),
            &store,
            &router,
            None,
            &[],
            None,
            None,
            None,
            &cancel,
        )
        .await
        .unwrap();
        assert!(result.all_ok());
    };
    one_shot(&spec(commit(repo, "initial"))).await;
    if !stream {
        for version in 2..=16 {
            let next = spec(commit(repo, &format!("version {version}")));
            backend.reset();
            one_shot(&next).await;
            let calls = backend.request_count();
            if grants {
                // Seed uses regular admission. The next push registers the
                // existing branch, then two reads, two writes and proof GET.
                assert_eq!(
                    calls,
                    if version == 2 { 11 } else { 5 },
                    "{:?}",
                    backend.requests()
                );
            } else {
                assert_eq!(calls, 8, "{:?}", backend.requests());
            }
        }
        return;
    }
    let mut pin = if grants {
        one_shot(&spec(commit(repo, "register"))).await;
        None
    } else {
        Some(PinnedGitRoot::open(layout.clone()).await.unwrap().unwrap())
    };
    for version in 2..=if grants { 4 } else { 16 } {
        let next = spec(commit(repo, &format!("version {version}")));
        backend.reset();
        assert!(
            stream_update(&mut pin, &cfg, &next, &router, &[], &cancel)
                .await
                .unwrap()
                .all_ok()
        );
        let calls = backend.request_count();
        {
            assert_eq!(
                calls,
                if version == 2 {
                    if grants { 5 } else { 4 }
                } else {
                    3
                },
                "{:?}",
                backend.requests()
            );
        }
    }
    let previous = git(repo, &["rev-parse", "HEAD"]);
    let winner = spec(commit(repo, "winner"));
    one_shot(&winner).await;
    git(repo, &["checkout", "--detach", &previous]);
    let loser = spec(commit(repo, "loser"));
    assert!(
        !stream_update(&mut pin, &cfg, &loser, &router, &[], &cancel)
            .await
            .unwrap()
            .all_ok()
    );
    pin.unwrap().release().await.unwrap();
    let view = crab_read::capsule_protocol::open_ref_view_from_root_for_push(
        &layout,
        crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap(),
        &BTreeSet::from([dst.into()]),
    )
    .await
    .unwrap();
    assert_eq!(view.refs()[dst], winner.src);
}

#[test]
fn small_pack_matches_git_for_nested_changes_and_duplicate_blobs() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Writer"]);
    git(repo, &["config", "user.email", "writer@example.invalid"]);
    let first = commit(repo, "initial");
    std::fs::create_dir(repo.join("nested")).unwrap();
    for path in ["nested/file", "second"] {
        std::fs::write(repo.join(path), "shared").unwrap();
    }
    git(repo, &["add", "nested", "second"]);
    let second = commit(repo, "next");
    let change = RefUpdate {
        ref_name: "refs/heads/main".into(),
        old_sha: Some(first.clone()),
        new_sha: second.clone(),
        force: false,
    };
    let cancel = CancellationToken::new();
    let build = |limit| {
        let mut objects = Some(small_pack::Objects::default());
        let candidates = incoming_native_candidates(
            &repo.join(".git"),
            &local_objects(&repo.join(".git")).unwrap(),
            std::slice::from_ref(&change),
            std::slice::from_ref(&first),
            &cancel,
            &mut objects,
        )
        .unwrap()
        .unwrap();
        assert!(candidates.is_empty());
        objects.unwrap().prepare(limit, &cancel).unwrap()
    };
    assert!(build(32).is_none());
    let prepared = build(0).unwrap();
    let pack = &prepared.packs[0];
    std::fs::write(repo.join("output.pack"), pack.pack_bytes()).unwrap();
    std::fs::write(repo.join("output.idx"), pack.index_bytes()).unwrap();
    std::fs::write(repo.join("output.rev"), pack.reverse_index_bytes()).unwrap();
    git(repo, &["verify-pack", "output.idx"]);
    let expected = git(
        repo,
        &[
            "rev-list",
            "--objects",
            "--no-object-names",
            &second,
            &format!("^{first}"),
        ],
    );
    assert_eq!(
        prepared
            .visibility_objects
            .unwrap()
            .into_iter()
            .map(|oid| oid.to_string())
            .collect::<BTreeSet<_>>(),
        expected.lines().map(str::to_owned).collect()
    );
}

#[test]
fn small_pack_includes_merge_side_history_and_declines_hidden_pointers() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Writer"]);
    git(repo, &["config", "user.email", "writer@example.invalid"]);
    let first = commit(repo, "base");
    let lfs = crab_git::lfs_pointer::LfsPointer {
        oid: [3; 32],
        size: 4096,
        extensions: vec![],
    };
    let native = crab_types::pointer::Pointer {
        file_hash: [7; 32],
        size: 1234,
        shard_hint: Some([8; 32]),
    };
    for (label, body) in [
        ("ordinary", vec![9; 128 * 1024]),
        ("native", native.serialize()),
        ("lfs", lfs.serialize()),
        ("oversized", vec![9; 4 * 1024 * 1024 + 1]),
    ] {
        git(repo, &["checkout", "-B", label, &first]);
        std::fs::write(repo.join("transient"), body).unwrap();
        git(repo, &["add", "transient"]);
        if label == "ordinary" {
            for name in [
                "generated-a",
                "generated-b",
                "generated-c",
                "generated-d",
                "generated-e",
                "generated-f",
            ] {
                let body = name.repeat(256 * 1024);
                std::fs::write(repo.join(name), body).unwrap();
                git(repo, &["add", name]);
            }
        }
        git(repo, &["commit", "-m", "side"]);
        git(repo, &["rm", "transient"]);
        std::fs::write(repo.join("kept"), label).unwrap();
        git(repo, &["add", "kept"]);
        git(repo, &["commit", "-m", "remove"]);
        git(repo, &["checkout", "-B", "main", &first]);
        git(repo, &["merge", "--no-ff", "-m", "merge", label]);
        let tip = git(repo, &["rev-parse", "HEAD"]);
        let database = local_objects(&repo.join(".git")).unwrap();
        assert_eq!(
            commit_range(&database, &tip, &first),
            Some(rev_list(repo, &tip, &first))
        );
        let mut objects = Some(small_pack::Objects::default());
        let cancel = CancellationToken::new();
        let pointers = incoming_native_candidates(
            &repo.join(".git"),
            &local_objects(&repo.join(".git")).unwrap(),
            &[RefUpdate {
                ref_name: "refs/heads/main".into(),
                old_sha: Some(first.clone()),
                new_sha: tip.clone(),
                force: false,
            }],
            std::slice::from_ref(&first),
            &cancel,
            &mut objects,
        )
        .unwrap()
        .unwrap();
        assert_eq!(pointers.len(), usize::from(label == "native"));
        let prepared = objects.and_then(|o| o.prepare(0, &cancel).unwrap());
        if label != "ordinary" {
            assert!(prepared.is_none(), "{label}");
            continue;
        }
        let prepared = prepared.unwrap();
        let expected = git(
            repo,
            &[
                "rev-list",
                "--objects",
                "--no-object-names",
                &tip,
                &format!("^{first}"),
            ],
        );
        assert_eq!(
            prepared
                .visibility_objects
                .unwrap()
                .into_iter()
                .map(|id| id.to_string())
                .collect::<BTreeSet<_>>(),
            expected.lines().map(str::to_owned).collect()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn linked_refs_recover_across_checkpoint_races_and_gc() {
    use crab_read::capsule_protocol::{
        CapsuleReadLimits, open_view, open_view_from_root_with_metadata,
    };
    use crab_remote::{checkpoint, repository_gc};
    use std::time::{Duration, SystemTime};

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Writer"]);
    git(repo, &["config", "user.email", "writer@example.invalid"]);
    let backend = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(InMemory::new()),
    ));
    let store = crate::storage::store::Store::new(backend.clone());
    let router = crate::storage::StoreLayout::new(store.clone(), "repos/history".into());
    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().into());
    let dst = "refs/heads/main";
    let cfg = PushConfig {
        direct_ref_grants: true,
        git_dir: Some(repo.join(".git")),
        ..Default::default()
    };
    let cancel = CancellationToken::new();
    let push = async |version: usize| {
        let src = commit(repo, &format!("version {version}"));
        let spec = PushSpec {
            src: src.clone(),
            dst: dst.into(),
            force: false,
        };
        let (result, _) = Box::pin(run(
            &cfg,
            &[spec],
            &store,
            &router,
            None,
            &[],
            None,
            None,
            None,
            &cancel,
        ))
        .await
        .unwrap();
        assert!(result.all_ok());
        src
    };
    let limit = 16 * 1024 * 1024;
    let limits = CapsuleReadLimits {
        max_capsule_bytes: limit,
        max_frontier_bytes: limit,
    };
    let base = crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), dst)
        .await
        .unwrap();
    let initial = push(0).await;
    assert_eq!(base.record().root().format(), 2);
    assert_eq!(
        open_view(&layout, limits).await.unwrap().refs()[dst],
        initial
    );
    let checkpoint = Box::pin(checkpoint::publish_capsule_checkpoint(
        &layout, 1, limit, &cancel,
    ))
    .await
    .unwrap();
    assert!(checkpoint.published);
    let upgraded = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    for i in 1..=5 {
        push(i).await;
    }
    let frozen = open_view_from_root_with_metadata(&layout, upgraded, limits)
        .await
        .unwrap();
    for i in 6..=12 {
        push(i).await;
    }
    let publish =
        || checkpoint::publish_capsule_checkpoint_from_view(&layout, &frozen, 1, limit, &cancel);
    assert!(Box::pin(publish()).await.unwrap().published);
    assert!(!Box::pin(publish()).await.unwrap().published);
    // Maintenance can cut a page beneath a newer head. A cheap scheduling hint
    // may overcount, but the captured view must reconcile the exact suffix.
    let root = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    backend.reset();
    let (hint, _, pending) = Box::pin(
        crab_read::capsule_protocol::CapsuleRepositoryCapture::inspect_repack(
            layout.clone(),
            root,
            limits,
        ),
    )
    .await
    .unwrap();
    assert_eq!(hint, 12);
    assert!(
        backend
            .requests()
            .iter()
            .all(|request| !request.location.contains("/capsules/"))
    );
    let tip = push(13).await;
    assert_eq!(Box::pin(pending).await.unwrap().capsule_count().unwrap(), 7);
    let current = open_view(&layout, limits).await.unwrap();
    assert_eq!(current.refs()[dst], tip);
    assert_eq!(current.capsule_count().unwrap(), 8);
    assert_eq!(frozen.capsule_count().unwrap(), 5);
    // Crossing history pages must not reopen a leaf for each admission section.
    let reader = crab_storage::StoreLayout::new(
        layout
            .store()
            .clone()
            .with_target_identity([3; 32])
            .with_capsule_read_ahead(),
        layout.repo_prefix().to_owned(),
    );
    backend.reset();
    let capture = Box::pin(
        crab_read::capsule_protocol::CapsuleRepositoryCapture::from_root(
            reader,
            crab_metadata::capsule_protocol::load_root(&layout)
                .await
                .unwrap(),
        ),
    )
    .await
    .unwrap();
    let view = Box::pin(capture.tip_bound_control_view(limits))
        .await
        .unwrap();
    Box::pin(view.tip_bound_transitions(&[dst.to_owned()]))
        .await
        .unwrap();
    let reads = backend.requests();
    for pointer in current.capsule_run_pointers() {
        let path = layout.capsule_path(pointer.hash());
        assert_eq!(
            reads.iter().filter(|r| r.location == path.as_ref()).count(),
            1,
            "{path}"
        );
    }
    let snapshot = current.git_snapshot().unwrap();
    // Age all objects beyond grace so only genuine reachability protects them.
    let scan = repository_gc::plan(
        &layout,
        repository_gc::Snapshot {
            root: current.root().root(),
            capsule_runs: current.capsule_run_pointers(),
            manifest: &snapshot.manifest,
            protected_keys: &Default::default(),
            snapshot_at: SystemTime::now() + Duration::from_hours(2),
            grace_period: repository_gc::MINIMUM_GRACE,
            reader_retirement_time: None,
            additional_objects: Vec::new(),
        },
        &cancel,
    )
    .await
    .unwrap();
    for run in current
        .capsule_run_pointers()
        .iter()
        .chain(frozen.capsule_run_pointers())
    {
        assert!(
            !scan
                .candidate_paths()
                .any(|key| key == &layout.capsule_path(run.hash()))
        );
    }
}
