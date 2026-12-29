use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use crab_git::{PackLocationIter, repack::NativeFetch, write_pack_reverse_index};
use crab_metadata::capsule_protocol::CapturedVisibility;
use crab_metadata::git_object_locator::{
    GitLocatorCoverage, GitObjectLocation, GitObjectLocatorEntry, GitObjectLocatorWriter,
    GitPackLocatorRecord,
};
use crab_metadata::manifest_store::{
    create_manifest, read_manifest, upload_segmented_bulk, write_manifest_cas,
};
use crab_metadata::manifests::{
    BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
};
use crab_remote_git::{
    BlameUnsupportedReason, ChangeKind, CompletedClosures, ContentClassification, CursorError,
    DiffClassification, DirectoryMetadata, EntryKind, EntryMode, Error, GeneratedPackLease,
    GeneratedPackLeaseAttempt, GeneratedPackLeaseError, GeneratedPackLeaseProvider, GitPath,
    GitVisibilityIndex, HistoryTraversal, ObjectLimits, OperationKind, OperationLimits, PackSpace,
    PageCursor, PageRequest, RemoteGitRepository, RemoteGitRuntime, RepositoryOptions, Revision,
    RuntimeOptions, TreeListingItem, TreeListingRequest,
};
use crab_storage::{Store, StoreLayout};
use crab_xet::hash::MerkleHash;
use futures_util::StreamExt as _;
use futures_util::stream::BoxStream;
use gix_pack::data::entry::Header;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;
use object_store::{
    CopyOptions, GetOptions, GetRange, GetResult, ListResult, MultipartUpload, ObjectMeta,
    ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use sha1::{Digest as _, Sha1};
use tokio::sync::{Mutex, Notify, OwnedMutexGuard, Semaphore};
use tokio_util::sync::CancellationToken;

mod shared_blame;

#[derive(Clone, Copy)]
enum DeltaKind {
    Ref,
    RefShared,
    Ofs,
}

struct PackFixture {
    _temp: tempfile::TempDir,
    pack: PathBuf,
    index: PathBuf,
    reverse: PathBuf,
    commit: gix_hash::ObjectId,
    root_commit: gix_hash::ObjectId,
    side_commit: gix_hash::ObjectId,
    semantic_base_commit: gix_hash::ObjectId,
    semantic_head_commit: gix_hash::ObjectId,
    nested_tag: gix_hash::ObjectId,
    blob_tag: gix_hash::ObjectId,
    unreachable: gix_hash::ObjectId,
    target: gix_hash::ObjectId,
    target_path: String,
    expected: Vec<u8>,
    base_path: String,
    base_offset: u64,
    base_expected: Vec<u8>,
    blob_paths: Vec<(String, Vec<u8>)>,
    shared_paths: Option<[(String, Vec<u8>); 2]>,
}

#[derive(Debug)]
struct CountingStore {
    inner: Arc<InMemory>,
    mutations: AtomicUsize,
    pack_gets: AtomicUsize,
    generated_pack_descriptor_gets: AtomicUsize,
    generated_pack_descriptor_puts: AtomicUsize,
    throttled_generated_pack_descriptor_gets: AtomicUsize,
    block_next_pack_get: AtomicBool,
    block_pack_offset: AtomicU64,
    pack_get_entered: Semaphore,
    release_pack_get: Notify,
    slow_pack_gets: AtomicBool,
    active_pack_gets: AtomicUsize,
    max_active_pack_gets: AtomicUsize,
}

impl CountingStore {
    fn new() -> Self {
        Self {
            inner: Arc::new(InMemory::new()),
            mutations: AtomicUsize::new(0),
            pack_gets: AtomicUsize::new(0),
            generated_pack_descriptor_gets: AtomicUsize::new(0),
            generated_pack_descriptor_puts: AtomicUsize::new(0),
            throttled_generated_pack_descriptor_gets: AtomicUsize::new(0),
            block_next_pack_get: AtomicBool::new(false),
            block_pack_offset: AtomicU64::new(u64::MAX),
            pack_get_entered: Semaphore::new(0),
            release_pack_get: Notify::new(),
            slow_pack_gets: AtomicBool::new(false),
            active_pack_gets: AtomicUsize::new(0),
            max_active_pack_gets: AtomicUsize::new(0),
        }
    }

    fn reset_pack_gets(&self) {
        self.pack_gets.store(0, Ordering::SeqCst);
    }

    fn reset_pack_activity(&self) {
        assert_eq!(self.active_pack_gets.load(Ordering::SeqCst), 0);
        self.max_active_pack_gets.store(0, Ordering::SeqCst);
    }

    fn pack_gets(&self) -> usize {
        self.pack_gets.load(Ordering::SeqCst)
    }

    fn generated_pack_descriptor_puts(&self) -> usize {
        self.generated_pack_descriptor_puts.load(Ordering::SeqCst)
    }

    fn reset_generated_pack_descriptor_gets(&self) {
        self.generated_pack_descriptor_gets
            .store(0, Ordering::SeqCst);
    }

    fn generated_pack_descriptor_gets(&self) -> usize {
        self.generated_pack_descriptor_gets.load(Ordering::SeqCst)
    }

    fn throttle_generated_pack_descriptor_gets(&self, attempts: usize) {
        self.throttled_generated_pack_descriptor_gets
            .store(attempts, Ordering::SeqCst);
    }

    fn block_next_pack_get(&self) {
        self.block_next_pack_get.store(true, Ordering::SeqCst);
    }

    fn block_pack_get_at(&self, pack_offset: u64) {
        self.block_pack_offset.store(pack_offset, Ordering::SeqCst);
    }

    async fn wait_for_blocked_pack_get(&self) {
        let permit = tokio::time::timeout(Duration::from_secs(5), self.pack_get_entered.acquire())
            .await
            .expect("blocked pack request starts")
            .expect("test semaphore remains open");
        permit.forget();
    }

    fn release_blocked_pack_get(&self) {
        self.release_pack_get.notify_one();
    }

    fn slow_pack_gets(&self) {
        self.slow_pack_gets.store(true, Ordering::SeqCst);
    }

    fn max_active_pack_gets(&self) -> usize {
        self.max_active_pack_gets.load(Ordering::SeqCst)
    }
}

impl std::fmt::Display for CountingStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("remote-git-counting-store")
    }
}

#[async_trait]
impl ObjectStore for CountingStore {
    async fn put_opts(
        &self,
        location: &ObjectPath,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        if location.as_ref().contains("/generated-packs/v1/requests/") {
            self.generated_pack_descriptor_puts
                .fetch_add(1, Ordering::SeqCst);
        }
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &ObjectPath,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &ObjectPath,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if location.as_ref().contains("/generated-packs/v1/requests/") {
            self.generated_pack_descriptor_gets
                .fetch_add(1, Ordering::SeqCst);
            if self
                .throttled_generated_pack_descriptor_gets
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
            {
                return Err(object_store::Error::Generic {
                    store: "remote-git-counting-store",
                    source: Box::new(std::io::Error::other(
                        "injected generated-pack descriptor throttling",
                    )),
                });
            }
        }
        if !options.head && location.as_ref().ends_with(".pack") {
            self.pack_gets.fetch_add(1, Ordering::SeqCst);
            struct ActiveGet<'a>(&'a AtomicUsize);
            impl Drop for ActiveGet<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let active = self.active_pack_gets.fetch_add(1, Ordering::SeqCst) + 1;
            let _active = ActiveGet(&self.active_pack_gets);
            self.max_active_pack_gets
                .fetch_max(active, Ordering::SeqCst);
            let range_start = options.range.as_ref().and_then(|range| match range {
                GetRange::Bounded(range) => Some(range.start),
                GetRange::Offset(offset) => Some(*offset),
                GetRange::Suffix(_) => None,
            });
            let block_pack_offset = self.block_pack_offset.load(Ordering::SeqCst);
            let block_base = range_start.is_some_and(|offset| {
                offset == block_pack_offset
                    && self
                        .block_pack_offset
                        .compare_exchange(
                            block_pack_offset,
                            u64::MAX,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        )
                        .is_ok()
            });
            if self.block_next_pack_get.swap(false, Ordering::SeqCst) || block_base {
                self.pack_get_entered.add_permits(1);
                self.release_pack_get.notified().await;
            }
            if self.slow_pack_gets.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            return self.inner.get_opts(location, options).await;
        }
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<ObjectPath>>,
    ) -> BoxStream<'static, object_store::Result<ObjectPath>> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.inner.delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &ObjectPath,
        to: &ObjectPath,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.inner.copy_opts(from, to, options).await
    }
}

impl PackFixture {
    fn new(delta_kind: DeltaKind) -> Self {
        let temp = tempfile::tempdir().expect("temporary pack fixture");
        let git_dir = temp.path().join("repo.git");
        git(&["init", "--bare", path(&git_dir)], None);

        let mut blobs = Vec::new();
        for object_index in 0..32usize {
            let mut data = vec![b'a'; 64 * 1024];
            let start = object_index * 97;
            if matches!(delta_kind, DeltaKind::RefShared) {
                // Keep base and delta entries larger than read-ahead windows so
                // shared-base tests exercise origin admission independently.
                blake3::Hasher::new().finalize_xof().fill(&mut data);
                blake3::Hasher::new()
                    .update(&(object_index as u64).to_le_bytes())
                    .finalize_xof()
                    .fill(&mut data[start..start + 8 * 1024]);
            } else {
                for (offset, byte) in data[start..start + 512].iter_mut().enumerate() {
                    *byte = b'A' + ((object_index + offset) % 26) as u8;
                }
            }
            data.extend_from_slice(format!("\nobject-{object_index:02}\n").as_bytes());
            let oid = hash_object(&git_dir, &data);
            blobs.push((format!("file-{object_index:02}.txt"), oid, data));
        }
        let empty_blob = hash_object(&git_dir, b"");
        let executable_blob = hash_object(&git_dir, b"#!/bin/sh\necho crab\n");
        let deep_blob = hash_object(&git_dir, b"deep content\n");
        let symlink_blob = hash_object(&git_dir, b"dir/nested/deep.txt");
        let non_utf8_blob = hash_object(&git_dir, b"raw name\n");
        let crab_pointer = b"version https://crab.dev/spec/v1\nfile-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\nsize 4294967296\n";
        let crab_pointer_blob = hash_object(&git_dir, crab_pointer);
        let lfs_pointer = b"version https://git-lfs.github.com/spec/v1\noid sha256:000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\nsize 8589934592\n";
        let lfs_pointer_blob = hash_object(&git_dir, lfs_pointer);
        let semantic_text_base = hash_object(&git_dir, b"before\n");
        let semantic_text_head = hash_object(&git_dir, b"after\n");
        let semantic_binary_base = hash_object(&git_dir, b"before\0binary\n");
        let semantic_binary_head = hash_object(&git_dir, b"after\0binary\n");
        let semantic_pointer_head = hash_object(
            &git_dir,
            b"version https://crab.dev/spec/v1\nfile-hash 101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f\nsize 4294967297\n",
        );

        let nested_tree = make_tree(&git_dir, &[(0o100644, "blob", deep_blob, b"deep.txt")]);
        let directory_tree = make_tree(&git_dir, &[(0o040000, "tree", nested_tree, b"nested")]);
        let submodule_tree = make_tree(&git_dir, &[(0o100644, "blob", empty_blob, b"README")]);
        let raw_name_tree = make_tree(
            &git_dir,
            &[
                (0o100644, "blob", non_utf8_blob, b"\xfe"),
                (0o100644, "blob", non_utf8_blob, b"\xff"),
                (0o100644, "blob", non_utf8_blob, b"\xffx"),
            ],
        );
        let ordered_tree = make_tree(
            &git_dir,
            &[
                (0o100644, "blob", deep_blob, b"item.ext"),
                (0o040000, "tree", nested_tree, b"item"),
                (0o100644, "blob", deep_blob, b"item0"),
                (0o100644, "blob", non_utf8_blob, b"\xfe.ext"),
                (0o040000, "tree", nested_tree, b"\xfe"),
                (0o100644, "blob", non_utf8_blob, b"\xfe0"),
            ],
        );
        let submodule_commit = parse_oid(&git(
            &[
                "--git-dir",
                path(&git_dir),
                "commit-tree",
                &submodule_tree.to_string(),
                "-m",
                "submodule fixture",
            ],
            None,
        ));

        let mut root_entries = blobs
            .iter()
            .map(|(name, oid, _)| (0o100644, "blob", *oid, name.as_bytes().to_vec()))
            .collect::<Vec<_>>();
        for index in 0..1_024usize {
            root_entries.push((
                0o100644,
                "blob",
                empty_blob,
                format!("flat-{index:04}.txt").into_bytes(),
            ));
        }
        root_entries.extend([
            (0o100644, "blob", empty_blob, b"..".to_vec()),
            (0o100644, "blob", empty_blob, b".git".to_vec()),
            (0o100644, "blob", empty_blob, b"empty".to_vec()),
            (0o100755, "blob", executable_blob, b"run.sh".to_vec()),
            (0o120000, "blob", symlink_blob, b"link".to_vec()),
            (
                0o100644,
                "blob",
                crab_pointer_blob,
                b"crab.pointer".to_vec(),
            ),
            (0o100644, "blob", lfs_pointer_blob, b"lfs.pointer".to_vec()),
            (0o100644, "blob", non_utf8_blob, b"\xff.txt".to_vec()),
            (0o040000, "tree", directory_tree, b"dir".to_vec()),
            (0o040000, "tree", raw_name_tree, b"raw".to_vec()),
            (0o040000, "tree", ordered_tree, b"ordered".to_vec()),
            (0o160000, "commit", submodule_commit, b"module".to_vec()),
        ]);
        let tree = make_tree_owned(&git_dir, &root_entries);
        let semantic_type_tree = make_tree(
            &git_dir,
            &[(0o100644, "blob", semantic_text_head, b"child")],
        );
        let semantic_base_tree = make_tree(
            &git_dir,
            &[
                (0o100644, "blob", semantic_binary_base, b"binary.dat"),
                (0o100644, "blob", semantic_text_base, b"mode.txt"),
                (0o100644, "blob", semantic_text_base, b"old-name.txt"),
                (0o100644, "blob", crab_pointer_blob, b"pointer.crab"),
                (0o040000, "tree", nested_tree, b"same"),
                (0o100644, "blob", semantic_text_base, b"text.txt"),
                (0o100644, "blob", semantic_text_base, b"type"),
                (0o100644, "blob", semantic_text_base, b"type.extra"),
            ],
        );
        let semantic_head_tree = make_tree(
            &git_dir,
            &[
                (0o100644, "blob", semantic_binary_head, b"binary.dat"),
                (0o100755, "blob", semantic_text_base, b"mode.txt"),
                (0o100644, "blob", semantic_text_base, b"new-name.txt"),
                (0o100644, "blob", semantic_pointer_head, b"pointer.crab"),
                (0o040000, "tree", nested_tree, b"same"),
                (0o100644, "blob", semantic_text_head, b"same.extra"),
                (0o100644, "blob", semantic_text_head, b"text.txt"),
                (0o040000, "tree", semantic_type_tree, b"type"),
                (0o100644, "blob", semantic_text_base, b"type.extra"),
            ],
        );
        let semantic_base_commit = parse_oid(&git(
            &[
                "--git-dir",
                path(&git_dir),
                "commit-tree",
                &semantic_base_tree.to_string(),
                "-m",
                "semantic base fixture",
            ],
            None,
        ));
        let semantic_head_commit = parse_oid(&git(
            &[
                "--git-dir",
                path(&git_dir),
                "commit-tree",
                &semantic_head_tree.to_string(),
                "-p",
                &semantic_base_commit.to_string(),
                "-m",
                "semantic head fixture",
            ],
            None,
        ));
        let root_commit = parse_oid(&git(
            &[
                "--git-dir",
                path(&git_dir),
                "commit-tree",
                &tree.to_string(),
                "-m",
                "root fixture",
            ],
            None,
        ));
        let side_commit = parse_oid(&git(
            &[
                "--git-dir",
                path(&git_dir),
                "commit-tree",
                &tree.to_string(),
                "-p",
                &root_commit.to_string(),
                "-m",
                "side fixture",
            ],
            None,
        ));
        let signed_commit = format!(
            "tree {tree}\nparent {root_commit}\nparent {side_commit}\nauthor Crab Test <test@crab.invalid> 1700000001 +0000\ncommitter Crab Test <test@crab.invalid> 1700000002 +0000\nencoding UTF-8\ngpgsig -----BEGIN PGP SIGNATURE-----\n test-signature\n -----END PGP SIGNATURE-----\n\nsigned merge fixture\n"
        );
        let commit = hash_typed_object(&git_dir, "commit", signed_commit.as_bytes());
        let unreachable = parse_oid(&git(
            &[
                "--git-dir",
                path(&git_dir),
                "commit-tree",
                &tree.to_string(),
                "-m",
                "unreachable fixture",
            ],
            None,
        ));
        let tag_one = format!(
            "object {commit}\ntype commit\ntag v1\ntagger Crab Test <test@crab.invalid> 1700000003 +0000\n\nfirst tag\n"
        );
        let tag_one = hash_typed_object(&git_dir, "tag", tag_one.as_bytes());
        let tag_two = format!(
            "object {tag_one}\ntype tag\ntag v2\ntagger Crab Test <test@crab.invalid> 1700000004 +0000\n\nnested tag\n-----BEGIN PGP SIGNATURE-----\ntest-signature\n-----END PGP SIGNATURE-----\n"
        );
        let nested_tag = hash_typed_object(&git_dir, "tag", tag_two.as_bytes());
        let blob_tag_body = format!(
            "object {}\ntype blob\ntag blob\ntagger Crab Test <test@crab.invalid> 1700000005 +0000\n\nblob tag\n",
            blobs[0].1
        );
        let blob_tag = hash_typed_object(&git_dir, "tag", blob_tag_body.as_bytes());

        let object_list = blobs
            .iter()
            .map(|(_, oid, _)| oid.to_string())
            .chain([
                empty_blob.to_string(),
                executable_blob.to_string(),
                deep_blob.to_string(),
                symlink_blob.to_string(),
                non_utf8_blob.to_string(),
                crab_pointer_blob.to_string(),
                lfs_pointer_blob.to_string(),
                semantic_text_base.to_string(),
                semantic_text_head.to_string(),
                semantic_binary_base.to_string(),
                semantic_binary_head.to_string(),
                semantic_pointer_head.to_string(),
                nested_tree.to_string(),
                directory_tree.to_string(),
                submodule_tree.to_string(),
                raw_name_tree.to_string(),
                ordered_tree.to_string(),
                submodule_commit.to_string(),
                tree.to_string(),
                semantic_type_tree.to_string(),
                semantic_base_tree.to_string(),
                semantic_head_tree.to_string(),
                semantic_base_commit.to_string(),
                semantic_head_commit.to_string(),
                root_commit.to_string(),
                side_commit.to_string(),
                commit.to_string(),
                unreachable.to_string(),
                tag_one.to_string(),
                nested_tag.to_string(),
                blob_tag.to_string(),
            ])
            .collect::<Vec<_>>()
            .join("\n");
        let base = temp.path().join("fixture");
        let depth = if matches!(delta_kind, DeltaKind::RefShared) {
            "1"
        } else {
            "32"
        };
        let mut args = vec![
            "--git-dir",
            path(&git_dir),
            "pack-objects",
            "--index-version=2",
            "--window=32",
            "--depth",
            depth,
            "--no-reuse-delta",
            "--no-reuse-object",
        ];
        if matches!(delta_kind, DeltaKind::Ofs) {
            args.push("--delta-base-offset");
        }
        args.push(path(&base));
        let pack_hash = String::from_utf8(git(&args, Some(format!("{object_list}\n").as_bytes())))
            .expect("pack hash UTF-8")
            .trim()
            .to_owned();
        let pack = temp.path().join(format!("fixture-{pack_hash}.pack"));
        let index = temp.path().join(format!("fixture-{pack_hash}.idx"));
        let reverse = temp.path().join(format!("fixture-{pack_hash}.rev"));
        write_pack_reverse_index(&index, &reverse).expect("write reverse index");

        let pack_bytes = fs::read(&pack).expect("read pack");
        let locations = PackLocationIter::open(
            &index,
            &reverse,
            fs::metadata(&pack).expect("pack metadata").len(),
        )
        .expect("open pack locations");
        let target = locations
            .filter_map(|location| location.ok())
            .find_map(|location| {
                if !blobs.iter().any(|(_, oid, _)| *oid == location.oid) {
                    return None;
                }
                let start = location.pack_offset as usize;
                let end = start + location.entry_len as usize;
                let entry = gix_pack::data::Entry::from_bytes(
                    &pack_bytes[start..end],
                    location.pack_offset,
                    20,
                )
                .ok()?;
                let requested = match delta_kind {
                    DeltaKind::Ref | DeltaKind::RefShared => {
                        matches!(entry.header, Header::RefDelta { .. })
                    }
                    DeltaKind::Ofs => matches!(entry.header, Header::OfsDelta { .. }),
                };
                requested.then_some(location.oid)
            })
            .expect("fixture must contain the requested delta kind");
        let (base, base_offset) = PackLocationIter::open(
            &index,
            &reverse,
            fs::metadata(&pack).expect("pack metadata").len(),
        )
        .expect("open pack locations")
        .filter_map(|location| location.ok())
        .find_map(|location| {
            if !blobs.iter().any(|(_, oid, _)| *oid == location.oid) {
                return None;
            }
            let start = location.pack_offset as usize;
            let end = start + location.entry_len as usize;
            let entry = gix_pack::data::Entry::from_bytes(
                &pack_bytes[start..end],
                location.pack_offset,
                20,
            )
            .ok()?;
            matches!(entry.header, Header::Blob).then_some((location.oid, location.pack_offset))
        })
        .expect("fixture must contain a base blob");
        let (target_path, _, expected) = blobs
            .iter()
            .find(|(_, oid, _)| *oid == target)
            .cloned()
            .expect("target blob metadata");
        let (base_path, _, base_expected) = blobs
            .iter()
            .find(|(_, oid, _)| *oid == base)
            .cloned()
            .expect("base blob metadata");
        let blob_paths = blobs
            .iter()
            .map(|(path, _, data)| (path.clone(), data.clone()))
            .collect();
        let shared_paths = if matches!(delta_kind, DeltaKind::RefShared) {
            let mut by_base = std::collections::HashMap::new();
            let blob_oids = blobs
                .iter()
                .map(|(_, oid, _)| *oid)
                .collect::<std::collections::HashSet<_>>();
            for location in PackLocationIter::open(
                &index,
                &reverse,
                fs::metadata(&pack).expect("pack metadata").len(),
            )
            .expect("open pack locations")
            {
                let location = location.expect("pack location");
                let start = location.pack_offset as usize;
                let end = start + location.entry_len as usize;
                let entry = gix_pack::data::Entry::from_bytes(
                    &pack_bytes[start..end],
                    location.pack_offset,
                    20,
                )
                .expect("pack entry");
                if blob_oids.contains(&location.oid)
                    && let Header::RefDelta { base_id } = entry.header
                {
                    by_base
                        .entry(base_id)
                        .or_insert_with(Vec::new)
                        .push(location.oid);
                }
            }
            let targets = by_base
                .get(&base)
                .filter(|targets| targets.len() >= 2)
                .expect("selected base must have two depth-one deltas");
            Some(std::array::from_fn(|index| {
                let oid = targets[index];
                let (path, _, data) = blobs
                    .iter()
                    .find(|(_, candidate, _)| *candidate == oid)
                    .expect("shared target blob");
                (path.clone(), data.clone())
            }))
        } else {
            None
        };
        Self {
            _temp: temp,
            pack,
            index,
            reverse,
            commit,
            root_commit,
            side_commit,
            semantic_base_commit,
            semantic_head_commit,
            nested_tag,
            blob_tag,
            unreachable,
            target,
            target_path,
            expected,
            base_path,
            base_offset,
            base_expected,
            blob_paths,
            shared_paths,
        }
    }
}

struct PublishedFixture {
    _source: tempfile::TempDir,
    source_git_dir: PathBuf,
    repository: RemoteGitRepository,
    runtime: Arc<RemoteGitRuntime>,
    backend: Arc<CountingStore>,
    store: Store,
    layout: StoreLayout<Store>,
    target: gix_hash::ObjectId,
    target_path: GitPath,
    expected: Vec<u8>,
    base_path: GitPath,
    base_offset: u64,
    base_expected: Vec<u8>,
    root_commit: gix_hash::ObjectId,
    side_commit: gix_hash::ObjectId,
    semantic_base_commit: gix_hash::ObjectId,
    semantic_head_commit: gix_hash::ObjectId,
    unreachable: gix_hash::ObjectId,
    blob_paths: Vec<(GitPath, Vec<u8>)>,
    shared_paths: Option<[(GitPath, Vec<u8>); 2]>,
}

async fn publish(
    delta_kind: DeltaKind,
    corrupt_target_crc: bool,
    options: RepositoryOptions,
) -> PublishedFixture {
    publish_with_runtime(
        delta_kind,
        corrupt_target_crc,
        options,
        RuntimeOptions::default(),
    )
    .await
}

async fn publish_with_runtime(
    delta_kind: DeltaKind,
    corrupt_target_crc: bool,
    options: RepositoryOptions,
    runtime_options: RuntimeOptions,
) -> PublishedFixture {
    publish_with_metrics(
        delta_kind,
        corrupt_target_crc,
        options,
        runtime_options,
        Arc::new(crab_remote_git::NoopMetrics),
    )
    .await
}

async fn publish_with_metrics(
    delta_kind: DeltaKind,
    corrupt_target_crc: bool,
    options: RepositoryOptions,
    runtime_options: RuntimeOptions,
    metrics: Arc<dyn crab_remote_git::RemoteGitMetrics>,
) -> PublishedFixture {
    let fixture = PackFixture::new(delta_kind);
    let pack_bytes = Bytes::from(fs::read(&fixture.pack).expect("read fixture pack"));
    let mut index_bytes = fs::read(&fixture.index).expect("read fixture index");
    if corrupt_target_crc {
        let index = gix_pack::index::File::at(&fixture.index, gix_hash::Kind::Sha1)
            .expect("open fixture index");
        assert_eq!(index.version(), gix_pack::index::Version::V2);
        let ordinal = index
            .lookup(fixture.target)
            .expect("target in fixture index");
        let crc_offset = 8 + 256 * 4 + index.num_objects() as usize * 20 + ordinal as usize * 4;
        let corrupt_crc = index.crc32_at_index(ordinal).expect("v2 CRC") ^ 1;
        index_bytes[crc_offset..crc_offset + 4].copy_from_slice(&corrupt_crc.to_be_bytes());
        // Captured reads select the Git index, not the mutable locator. Keep the
        // index checksum valid so decoding reaches the entry CRC boundary.
        let checksum_offset = index_bytes.len() - 20;
        let checksum = Sha1::digest(&index_bytes[..checksum_offset]);
        index_bytes[checksum_offset..].copy_from_slice(&checksum);
    }
    let reverse_index_bytes =
        Bytes::from(fs::read(&fixture.reverse).expect("read fixture reverse index"));
    let pack_id = MerkleHash::from_hex(blake3::hash(&pack_bytes).to_hex().as_str())
        .expect("raw BLAKE3 pack identity");
    let pack_size = pack_bytes.len() as u64;
    let backend = Arc::new(CountingStore::new());
    let inner: Arc<dyn ObjectStore> = backend.clone();
    let store = Store::new(Arc::clone(&inner));
    let layout = StoreLayout::new(store.clone(), "org/repo".to_owned());
    crab_metadata::layout_descriptor::ensure_canonical_layout(&store, &layout)
        .await
        .expect("fixture captured layout");
    inner
        .put(&layout.pack_path(&pack_id), pack_bytes.into())
        .await
        .expect("upload pack");
    inner
        .put(&layout.pack_index_path(&pack_id), index_bytes.into())
        .await
        .expect("upload index");
    inner
        .put(
            &layout.pack_reverse_index_path(&pack_id),
            reverse_index_bytes.into(),
        )
        .await
        .expect("upload reverse index");

    let locations = PackLocationIter::open(&fixture.index, &fixture.reverse, pack_size)
        .expect("open fixture locations")
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("collect fixture locations");
    let object_count = locations.len() as u64;
    let pack_manifest = PackManifestEntry {
        pack_id: pack_id.to_string(),
        size: pack_size,
        content_hash: pack_id.to_string(),
        ref_tips: vec![
            fixture.commit.to_string(),
            fixture.semantic_head_commit.to_string(),
        ],
        object_count,
    };
    let (pack_index_hash, _, pack_index) =
        compact_pack_index(1, &[pack_manifest]).expect("pack inventory");
    let (shard_index_hash, _, shard_index) =
        compact_shard_index(1, &[]).expect("empty shard inventory");
    upload_segmented_bulk(
        &store,
        &layout,
        &BulkData {
            shard_index,
            pack_index,
        },
    )
    .await
    .expect("upload inventories");

    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = 1;
    manifest.refs = BTreeMap::from([
        ("refs/heads/main".to_owned(), fixture.commit.to_string()),
        (
            "refs/heads/semantic-base".to_owned(),
            fixture.semantic_base_commit.to_string(),
        ),
        (
            "refs/heads/semantic-head".to_owned(),
            fixture.semantic_head_commit.to_string(),
        ),
        (
            "refs/heads/root".to_owned(),
            fixture.root_commit.to_string(),
        ),
        ("refs/tags/blob".to_owned(), fixture.blob_tag.to_string()),
        ("refs/tags/v2".to_owned(), fixture.nested_tag.to_string()),
    ]);
    manifest
        .peeled_refs
        .insert("refs/tags/v2".to_owned(), fixture.commit.to_string());
    manifest.pack_index_hash = pack_index_hash;
    manifest.shard_index_hash = shard_index_hash;
    manifest.seal_git_validation();
    create_manifest(&store, &layout, &manifest)
        .await
        .expect("create manifest");

    let coverage = GitLocatorCoverage {
        generation: 1,
        pack_index_hash: crab_xet::hash::MerkleHash::from_hex(&manifest.pack_index_hash)
            .expect("pack index hash"),
    };
    let record = GitPackLocatorRecord {
        pack_id,
        committed_generation: 1,
        pack_index_hash: coverage.pack_index_hash,
        object_count,
        pack_size,
    };
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&inner), "org/repo")
        .await
        .expect("open locator writer");
    let binding = writer
        .bind_packs(&[record])
        .await
        .expect("bind fixture pack")[0];
    let entries = locations
        .into_iter()
        .map(|location| GitObjectLocatorEntry {
            oid: location.oid.as_bytes().try_into().expect("SHA-1 object ID"),
            location: GitObjectLocation {
                pack_offset: location.pack_offset,
                entry_len: location.entry_len,
                crc32: location.crc32,
            },
            metadata: Default::default(),
        })
        .collect::<Vec<_>>();
    writer
        .write_locations(binding, &entries)
        .await
        .expect("write fixture locations");
    writer
        .set_coverage(coverage)
        .await
        .expect("publish locator coverage");
    writer.close().await.expect("close locator writer");

    let cancellation = CancellationToken::new();
    let runtime = Arc::new(RemoteGitRuntime::new(runtime_options, metrics).expect("runtime"));
    let repository = capture_fixture_repository(
        layout.clone(),
        crab_remote_git::RepositoryIdentity::new("memory", "org/repo", 1).expect("identity"),
        Arc::clone(&runtime),
        options,
        &cancellation,
    )
    .await
    .expect("open repository");
    PublishedFixture {
        source_git_dir: fixture._temp.path().join("repo.git"),
        _source: fixture._temp,
        repository,
        runtime,
        backend,
        store,
        layout,
        target: fixture.target,
        target_path: GitPath::new(Bytes::from(fixture.target_path)).expect("target path"),
        expected: fixture.expected,
        base_path: GitPath::new(Bytes::from(fixture.base_path)).expect("base path"),
        base_offset: fixture.base_offset,
        base_expected: fixture.base_expected,
        root_commit: fixture.root_commit,
        side_commit: fixture.side_commit,
        semantic_base_commit: fixture.semantic_base_commit,
        semantic_head_commit: fixture.semantic_head_commit,
        unreachable: fixture.unreachable,
        blob_paths: fixture
            .blob_paths
            .into_iter()
            .map(|(path, bytes)| (GitPath::new(Bytes::from(path)).expect("blob path"), bytes))
            .collect(),
        shared_paths: fixture.shared_paths.map(|paths| {
            paths
                .map(|(path, bytes)| (GitPath::new(Bytes::from(path)).expect("shared path"), bytes))
        }),
    }
}

async fn read_target(fixture: &PublishedFixture) -> crab_remote_git::Result<Bytes> {
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await?;
    read_target_in_operation(fixture, operation).await
}

async fn read_target_in_operation(
    fixture: &PublishedFixture,
    operation: crab_remote_git::OperationContext,
) -> crab_remote_git::Result<Bytes> {
    let result = async {
        let revision = Revision::Reference("refs/heads/main".to_owned());
        let snapshot = fixture.repository.snapshot(&revision, &operation).await?;
        snapshot
            .read_blob(&fixture.target_path, &operation)
            .await
            .map(|blob| blob.bytes)
    }
    .await;
    operation.finish(result).await
}

// Protocol-independent query fixtures provide the validated captured contract;
// production capture belongs to crab-read's Capsule owner, never this Git crate.
async fn capture_fixture_repository(
    layout: StoreLayout<Store>,
    identity: crab_remote_git::RepositoryIdentity,
    runtime: Arc<RemoteGitRuntime>,
    options: RepositoryOptions,
    cancellation: &CancellationToken,
) -> crab_remote_git::Result<RemoteGitRepository> {
    let snapshot = crab_metadata::manifest_store::read_repository_snapshot(layout.store(), &layout)
        .await
        .map_err(Error::Metadata)?;
    RemoteGitRepository::from_snapshot(layout, &snapshot, identity, runtime, options, cancellation)
        .await
}

async fn reopen_fixture(
    fixture: &PublishedFixture,
) -> (RemoteGitRepository, Arc<RemoteGitRuntime>) {
    reopen_fixture_with(fixture, RemoteGitRuntime::default()).await
}

async fn reopen_fixture_with(
    fixture: &PublishedFixture,
    runtime: RemoteGitRuntime,
) -> (RemoteGitRepository, Arc<RemoteGitRuntime>) {
    let runtime = Arc::new(runtime);
    let repository = capture_fixture_repository(
        fixture.layout.clone(),
        crab_remote_git::RepositoryIdentity::new("memory", "org/repo", 1).expect("identity"),
        Arc::clone(&runtime),
        RepositoryOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect("reopen fixture");
    (repository, runtime)
}

#[tokio::test]
async fn canonical_snapshot_reads_deltas_without_catalog_or_remote_mutation() {
    for kind in [DeltaKind::Ref, DeltaKind::Ofs, DeltaKind::RefShared] {
        let fixture = publish(kind, false, RepositoryOptions::default()).await;
        crab_metadata::layout_descriptor::ensure_canonical_layout(&fixture.store, &fixture.layout)
            .await
            .expect("canonical descriptor");
        let snapshot = crab_metadata::manifest_store::read_repository_snapshot(
            &fixture.store,
            &fixture.layout,
        )
        .await
        .expect("pinned snapshot");
        let catalog = ObjectPath::from(crab_metadata::git_object_locator::git_object_locator_path(
            fixture.layout.repo_prefix(),
        ));
        let entries = fixture
            .backend
            .inner
            .list(Some(&catalog))
            .collect::<Vec<_>>()
            .await;
        for entry in entries {
            fixture
                .backend
                .inner
                .delete(&entry.expect("catalog entry").location)
                .await
                .expect("remove test catalog");
        }
        let runtime = Arc::new(RemoteGitRuntime::default());
        fixture.backend.mutations.store(0, Ordering::SeqCst);
        let repository = RemoteGitRepository::from_snapshot(
            fixture.layout.clone(),
            &snapshot,
            fixture.repository.identity().clone(),
            Arc::clone(&runtime),
            RepositoryOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .expect("open without catalog");
        let operation = repository
            .operation(OperationKind::Repository, &CancellationToken::new())
            .await
            .expect("journal-backed operation");
        repository
            .snapshot(
                &Revision::parse("refs/heads/main").expect("main revision"),
                &operation,
            )
            .await
            .expect("journal-backed branch snapshot");
        let result = operation.read_object(fixture.target).await;
        let object = operation
            .finish(result)
            .await
            .expect("canonical delta read");
        runtime.shutdown().await;
        assert_eq!(
            (
                object.data.as_ref(),
                fixture.backend.mutations.load(Ordering::SeqCst)
            ),
            (fixture.expected.as_slice(), 0)
        );
        fixture.runtime.shutdown().await;
    }
}

#[tokio::test]
async fn canonical_snapshot_does_not_reuse_misses_from_another_inventory() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    crab_metadata::layout_descriptor::ensure_canonical_layout(&fixture.store, &fixture.layout)
        .await
        .expect("canonical descriptor");
    let current =
        crab_metadata::manifest_store::read_repository_snapshot(&fixture.store, &fixture.layout)
            .await
            .expect("current snapshot");
    let mut empty = Manifest::default_for_repo("refs/heads/main");
    empty.generation = current.manifest.generation;
    empty.seal_git_validation();
    let journal = crab_metadata::ref_journal::materialize_ref_journal(
        &fixture.store,
        &fixture.layout,
        &empty,
        &[],
        &[],
        &BTreeSet::new(),
    )
    .await
    .expect("empty journal projection");
    let before = crab_metadata::manifest_store::RepositorySnapshot {
        layout: current.layout.clone(),
        manifest: empty,
        manifest_etag: current.manifest_etag.clone(),
        journal,
    };
    let runtime = Arc::new(RemoteGitRuntime::default());
    let cancellation = CancellationToken::new();
    let old = crab_remote_git::OperationContext::from_snapshot(
        fixture.layout.clone(),
        &before,
        fixture.repository.identity().clone(),
        Arc::clone(&runtime),
        RepositoryOptions::default(),
        &cancellation,
    )
    .await
    .expect("old snapshot");
    let missing = old.read_object(fixture.target).await;
    assert!(matches!(
        old.finish(missing).await,
        Err(Error::ObjectNotFound { .. })
    ));
    let new = crab_remote_git::OperationContext::from_snapshot(
        fixture.layout.clone(),
        &current,
        fixture.repository.identity().clone(),
        Arc::clone(&runtime),
        RepositoryOptions::default(),
        &cancellation,
    )
    .await
    .expect("new snapshot with the same base generation");
    let found = new.read_object(fixture.target).await;
    assert_eq!(
        new.finish(found)
            .await
            .expect("new inventory object")
            .data
            .as_ref(),
        fixture.expected
    );
    runtime.shutdown().await;
    fixture.runtime.shutdown().await;
}

fn contains_limit_exceeded(error: &Error, expected_limit: &str) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = current {
        if let Some(Error::SharedRead { source }) = error.downcast_ref::<Error>() {
            current = Some(source.as_ref());
            continue;
        }
        if matches!(error.downcast_ref::<Error>(), Some(Error::LimitExceeded { limit, .. }) if *limit == expected_limit)
        {
            return true;
        }
        current = error
            .downcast_ref::<std::io::Error>()
            .and_then(|error| {
                error
                    .get_ref()
                    .map(|source| source as &(dyn std::error::Error + 'static))
            })
            .or_else(|| error.source());
    }
    false
}

fn contains_crc_mismatch(error: &Error, expected_oid: gix_hash::ObjectId) -> bool {
    // Single-flight readers can retain shared ownership of the original error.
    // Check the integrity cause and object identity, independent of scheduling.
    match error {
        Error::PackedEntryCrcMismatch { oid } => *oid == expected_oid,
        Error::SharedRead { source } => contains_crc_mismatch(source, expected_oid),
        _ => false,
    }
}

fn contains_cancelled(error: &Error) -> bool {
    match error {
        Error::Cancelled => true,
        Error::SharedRead { source } => contains_cancelled(source),
        Error::CloseAfterFailure { operation, .. } => contains_cancelled(operation),
        _ => false,
    }
}

fn contains_corruption(error: &Error, expected_stage: crab_remote_git::CorruptionStage) -> bool {
    match error {
        Error::Corrupt { stage } => *stage == expected_stage,
        Error::SharedRead { source } => contains_corruption(source, expected_stage),
        Error::CloseAfterFailure { operation, .. } => {
            contains_corruption(operation, expected_stage)
        }
        _ => false,
    }
}

fn fixture_object_ids(fixture: &PublishedFixture) -> Vec<gix_hash::ObjectId> {
    let output = git(
        &[
            "--git-dir",
            path(&fixture.source_git_dir),
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ],
        None,
    );
    String::from_utf8(output)
        .expect("object list is UTF-8")
        .lines()
        .map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).expect("full SHA-1"))
        .collect()
}

fn fixture_pack_path(fixture: &PublishedFixture, extension: &str) -> PathBuf {
    fs::read_dir(fixture._source.path())
        .expect("read source pack directory")
        .map(|entry| entry.expect("source pack entry").path())
        .find(|path| {
            path.extension()
                .is_some_and(|candidate| candidate == extension)
        })
        .expect("source pack artifact")
}

fn fixture_pack_id(pack: &[u8]) -> MerkleHash {
    MerkleHash::from_hex(blake3::hash(pack).to_hex().as_str()).expect("raw BLAKE3 pack identity")
}

fn strict_pack_objects(pack_path: &Path, source_git_dir: &Path) -> (BTreeSet<String>, usize) {
    let repository = tempfile::tempdir().expect("temporary strict-pack repository");
    git(&["init", "--bare", path(repository.path())], None);
    let pack = fs::File::open(pack_path).expect("open generated pack");
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(repository.path())
        .args(["index-pack", "--stdin"])
        .stdin(Stdio::from(pack))
        .output()
        .expect("run structural index-pack");
    assert!(
        output.status.success(),
        "structural index-pack failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let checksum_output = String::from_utf8(output.stdout).expect("index-pack checksum is UTF-8");
    let checksum = checksum_output
        .split_whitespace()
        .next_back()
        .expect("index-pack returns a checksum");
    let index = repository
        .path()
        .join("objects/pack")
        .join(format!("pack-{checksum}.idx"));
    let output = Command::new("git")
        .args(["verify-pack", "-v"])
        .arg(index)
        .output()
        .expect("run verify-pack");
    assert!(
        output.status.success(),
        "verify-pack failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let verify_output = String::from_utf8(output.stdout).expect("verify-pack output is UTF-8");
    let objects = verify_output
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|value| value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_owned)
        .collect();
    let deltas = verify_output
        .lines()
        .filter(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            fields.first().is_some_and(|value| value.len() == 40) && fields.len() >= 7
        })
        .count();

    let strict_repository = tempfile::tempdir().expect("temporary strict fsck repository");
    git(&["init", "--bare", path(strict_repository.path())], None);
    let alternates = strict_repository.path().join("objects/info/alternates");
    fs::write(
        alternates,
        format!("{}\n", source_git_dir.join("objects").display()),
    )
    .expect("write source object alternate");
    let pack = fs::File::open(pack_path).expect("reopen generated pack");
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(strict_repository.path())
        .args([
            "index-pack",
            "--strict=hasDotdot=ignore,hasDotgit=ignore",
            "--stdin",
        ])
        .stdin(Stdio::from(pack))
        .output()
        .expect("run strict index-pack");
    assert!(
        output.status.success(),
        "strict index-pack failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (objects, deltas)
}

fn fixture_ref_delta_base(fixture: &PublishedFixture) -> gix_hash::ObjectId {
    let pack = fs::read(fixture_pack_path(fixture, "pack")).expect("read fixture pack");
    let index = fixture_pack_path(fixture, "idx");
    let reverse = fixture_pack_path(fixture, "rev");
    PackLocationIter::open(&index, &reverse, pack.len() as u64)
        .expect("open fixture locations")
        .map(|location| location.expect("fixture location"))
        .find_map(|location| {
            if location.oid != fixture.target {
                return None;
            }
            let start = location.pack_offset as usize;
            let end = start + location.entry_len as usize;
            let entry =
                gix_pack::data::Entry::from_bytes(&pack[start..end], location.pack_offset, 20)
                    .expect("target pack entry");
            match entry.header {
                Header::RefDelta { base_id } => Some(base_id),
                _ => None,
            }
        })
        .expect("target must be a REF delta")
}

fn strict_thin_pack(pack_path: &Path, source_git_dir: &Path) {
    let repository = tempfile::tempdir().expect("temporary thin-pack repository");
    git(&["init", "--bare", path(repository.path())], None);
    fs::write(
        repository.path().join("objects/info/alternates"),
        format!("{}\n", source_git_dir.join("objects").display()),
    )
    .expect("write source object alternate");
    let pack = fs::File::open(pack_path).expect("open generated thin pack");
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(repository.path())
        .args([
            "index-pack",
            "--fix-thin",
            "--strict=hasDotdot=ignore,hasDotgit=ignore",
            "--stdin",
        ])
        .stdin(Stdio::from(pack))
        .output()
        .expect("run strict thin index-pack");
    assert!(
        output.status.success(),
        "strict thin index-pack failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn assert_runtime_is_within_configured_bounds(
    runtime: &RemoteGitRuntime,
    options: RuntimeOptions,
) {
    let occupancy = runtime.snapshot().await;
    assert_eq!(occupancy.active_object_flights, 0);
    assert_eq!(occupancy.active_pack_index_flights, 0);
    assert_eq!(occupancy.active_generated_pack_flights, 0);
    assert!(occupancy.object_entries <= options.max_object_cache_entries);
    assert!(occupancy.object_bytes <= options.max_object_cache_bytes);
    assert!(occupancy.pack_index_entries <= options.max_pack_index_cache_entries);
    assert!(occupancy.pack_index_bytes <= options.max_pack_index_cache_bytes);
    assert!(occupancy.parsed_entries <= options.max_parsed_cache_entries);
    assert!(occupancy.parsed_bytes <= options.max_parsed_cache_bytes);
    assert!(occupancy.blame_entries <= options.max_blame_cache_entries);
    assert!(occupancy.blame_bytes <= options.max_blame_cache_bytes);
    assert!(occupancy.negative_entries <= options.max_negative_cache_entries);
    assert!(occupancy.negative_bytes <= options.max_negative_cache_bytes);
}

#[tokio::test(flavor = "multi_thread")]
async fn exact_single_pack_closure_reuses_the_verified_canonical_pack() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let object_ids = fixture_object_ids(&fixture);
    let source_bytes = fs::read(fixture_pack_path(&fixture, "pack")).expect("read canonical pack");

    fixture.backend.reset_pack_gets();
    let generated = fixture
        .repository
        .generate_pack(&object_ids, &CancellationToken::new())
        .await
        .expect("generate exact pack");

    assert_eq!(fixture.backend.pack_gets(), 1);
    assert_eq!(
        fs::read(generated.path()).expect("read generated pack"),
        source_bytes
    );
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn single_pack_reuse_rejects_a_valid_index_for_another_pack() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let object_ids = fixture_object_ids(&fixture);
    let pack = fs::read(fixture_pack_path(&fixture, "pack")).expect("read canonical pack");
    let pack_id = fixture_pack_id(&pack);
    let mut index = fs::read(fixture_pack_path(&fixture, "idx")).expect("read canonical index");
    let pack_checksum = index.len() - 40;
    index[pack_checksum] ^= 1;
    let index_checksum = index.len() - 20;
    let checksum = Sha1::digest(&index[..index_checksum]);
    index[index_checksum..].copy_from_slice(&checksum);
    fixture
        .backend
        .inner
        .put(
            &fixture.layout.pack_index_path(&pack_id),
            Bytes::from(index).into(),
        )
        .await
        .expect("replace pack index");

    fixture.backend.reset_pack_gets();
    let error = fixture
        .repository
        .generate_pack(&object_ids, &CancellationToken::new())
        .await
        .expect_err("mismatched pack checksum must reject canonical reuse");

    assert!(contains_corruption(
        &error,
        crab_remote_git::CorruptionStage::PackEntry
    ));
    assert_eq!(fixture.backend.pack_gets(), 1);
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn single_pack_reuse_rejects_corrupt_pack_content() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let object_ids = fixture_object_ids(&fixture);
    let mut pack = fs::read(fixture_pack_path(&fixture, "pack")).expect("read canonical pack");
    let pack_id = fixture_pack_id(&pack);
    pack[12] ^= 1;
    fixture
        .backend
        .inner
        .put(
            &fixture.layout.pack_path(&pack_id),
            Bytes::from(pack).into(),
        )
        .await
        .expect("replace pack");

    let error = fixture
        .repository
        .generate_pack(&object_ids, &CancellationToken::new())
        .await
        .expect_err("corrupt pack must reject canonical reuse");

    assert!(contains_corruption(
        &error,
        crab_remote_git::CorruptionStage::PackEntry
    ));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn single_pack_reuse_checks_response_limit_before_pack_download() {
    let options = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_response_bytes: 1,
            ..OperationLimits::default()
        },
    )
    .expect("repository options");
    let fixture = publish(DeltaKind::Ofs, false, options).await;
    let object_ids = fixture_object_ids(&fixture);

    fixture.backend.reset_pack_gets();
    let error = fixture
        .repository
        .generate_pack(&object_ids, &CancellationToken::new())
        .await
        .expect_err("oversized pack must fail before download");

    assert!(contains_limit_exceeded(&error, "pack response bytes"));
    assert_eq!(fixture.backend.pack_gets(), 0);
    fixture.runtime.shutdown().await;
}

/// Local disk that counts what responses hold.
struct Disk {
    directory: tempfile::TempDir,
    capacity: u64,
    used: AtomicU64,
    peak: AtomicU64,
    refused: Notify,
}

impl Disk {
    fn new(capacity: u64) -> Arc<Self> {
        Arc::new(Self {
            directory: tempfile::tempdir().expect("response directory"),
            capacity,
            used: AtomicU64::new(0),
            peak: AtomicU64::new(0),
            refused: Notify::new(),
        })
    }

    fn used(&self) -> u64 {
        self.used.load(Ordering::SeqCst)
    }

    fn runtime(self: &Arc<Self>) -> RemoteGitRuntime {
        RemoteGitRuntime::default().with_pack_space(Arc::clone(self) as Arc<dyn PackSpace>)
    }
}

impl PackSpace for Disk {
    fn directory(&self) -> &Path {
        self.directory.path()
    }

    fn capacity(&self) -> u64 {
        self.capacity
    }

    fn try_acquire(&self, bytes: u64) -> bool {
        let fits = |used: u64| Some(used + bytes).filter(|used| *used <= self.capacity);
        let Ok(before) = self
            .used
            .try_update(Ordering::SeqCst, Ordering::SeqCst, fits)
        else {
            self.refused.notify_one();
            return false;
        };
        self.peak.fetch_max(before + bytes, Ordering::SeqCst);
        true
    }

    fn release(&self, bytes: u64) {
        self.used.fetch_sub(bytes, Ordering::SeqCst);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_response_holds_local_disk_as_long_as_its_files() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let objects = fixture_object_ids(&fixture);
    let native = NativeFetch {
        wants: vec![fixture.root_commit],
        ..NativeFetch::default()
    };
    let source = fs::metadata(fixture_pack_path(&fixture, "pack"))
        .expect("source pack")
        .len();
    let cancel = CancellationToken::new();
    // Git builds a native response beside the packs that it reads.
    for (kind, least) in [("reused", source), ("copied", 1), ("native", 2 * source)] {
        let disk = Disk::new(u64::MAX);
        let (repository, runtime) = reopen_fixture_with(&fixture, disk.runtime()).await;
        let pack = match kind {
            "reused" => repository.generate_pack(&objects, &cancel).await,
            "copied" => repository.generate_pack(&objects[1..], &cancel).await,
            _ => {
                repository
                    .generate_native_fetch_pack(&native, &cancel)
                    .await
            }
        }
        .expect(kind);
        assert!(disk.peak.load(Ordering::SeqCst) >= least, "{kind}");
        assert_eq!(disk.used(), pack.size(), "{kind}");
        assert!(pack.path().starts_with(disk.directory()), "{kind}");
        let files = fs::read_dir(disk.directory()).expect("response directory");
        assert_eq!(files.count(), 1, "{kind}");
        let copy = pack.clone();
        drop(pack);
        assert_eq!(disk.used(), copy.size(), "{kind}");
        drop(copy);
        assert_eq!(disk.used(), 0, "{kind}");
        runtime.shutdown().await;
    }
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_response_waits_for_local_disk_before_it_reads_a_pack() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let objects = fixture_object_ids(&fixture);
    let source = fs::metadata(fixture_pack_path(&fixture, "pack"))
        .expect("source pack")
        .len();
    let disk = Disk::new(source);
    let (repository, runtime) = reopen_fixture_with(&fixture, disk.runtime()).await;
    assert!(disk.try_acquire(1), "another response takes its space");
    fixture.backend.reset_pack_gets();
    let waiting = tokio::spawn({
        let repository = repository.clone();
        async move {
            repository
                .generate_pack(&objects, &CancellationToken::new())
                .await
        }
    });
    disk.refused.notified().await;
    assert_eq!(fixture.backend.pack_gets(), 0);
    disk.release(1);
    let pack = waiting.await.expect("task").expect("reused pack");
    assert_eq!(pack.size(), source);

    let native = NativeFetch {
        wants: vec![fixture.root_commit],
        ..NativeFetch::default()
    };
    let error = repository
        .generate_native_fetch_pack(&native, &CancellationToken::new())
        .await
        .expect_err("sources and response never fit");
    assert!(contains_limit_exceeded(
        &error,
        "local disk space for response packs"
    ));
    drop(pack);
    assert_eq!(disk.used(), 0);
    runtime.shutdown().await;
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repository_can_use_other_local_disk_than_its_runtime() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let objects = fixture_object_ids(&fixture);
    let (shared, own) = (Disk::new(0), Disk::new(u64::MAX));
    let (repository, runtime) = reopen_fixture_with(&fixture, shared.runtime()).await;
    assert!(!repository.can_fetch_natively().expect("shared disk"));
    let repository = repository.with_pack_space(Arc::clone(&own) as Arc<dyn PackSpace>);
    assert!(repository.can_fetch_natively().expect("own disk"));
    let cancel = CancellationToken::new();
    let pack = repository.generate_pack(&objects, &cancel).await;
    assert_eq!(own.used(), pack.expect("reused pack").size());
    runtime.shutdown().await;
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_native_fetch_of_known_history_is_an_empty_pack() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let known = NativeFetch {
        wants: vec![fixture.root_commit],
        common_haves: vec![fixture.root_commit],
        ..NativeFetch::default()
    };
    let cancel = CancellationToken::new();
    let pack = fixture
        .repository
        .generate_native_fetch_pack(&known, &cancel)
        .await
        .expect("empty pack");
    assert_eq!(pack.object_count(), 0);
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_single_pack_reuse_stops_a_blocked_download() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let object_ids = fixture_object_ids(&fixture);
    let repository = fixture.repository.clone();
    let cancellation = CancellationToken::new();
    let task_cancellation = cancellation.clone();

    fixture.backend.block_next_pack_get();
    let task = tokio::spawn(async move {
        repository
            .generate_pack(&object_ids, &task_cancellation)
            .await
    });
    fixture.backend.wait_for_blocked_pack_get().await;
    cancellation.cancel();
    let error = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("cancelled pack download returns promptly")
        .expect("pack task joins")
        .expect_err("cancelled pack download fails");

    assert!(contains_cancelled(&error));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn subset_pack_generation_does_not_reuse_the_canonical_pack() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let mut object_ids = fixture_object_ids(&fixture);
    let omitted = object_ids.pop().expect("fixture has objects");
    let source_bytes = fs::read(fixture_pack_path(&fixture, "pack")).expect("read canonical pack");

    fixture.backend.reset_pack_gets();
    let generated = fixture
        .repository
        .generate_pack(&object_ids, &CancellationToken::new())
        .await
        .expect("generate subset pack");

    assert_eq!(generated.object_count() as usize, object_ids.len());
    assert_ne!(
        fs::read(generated.path()).expect("read generated pack"),
        source_bytes,
        "subset response must not disclose the complete canonical pack containing {omitted}"
    );
    let (packed_objects, deltas) = strict_pack_objects(generated.path(), &fixture.source_git_dir);
    assert_eq!(
        packed_objects,
        object_ids
            .iter()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>()
    );
    assert!(deltas > 0, "OFS delta payloads should be preserved");
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shallow_fetch_pack_uses_pinned_inventory_and_exact_boundary() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let want = fixture
        .repository
        .refs()
        .entries
        .iter()
        .find(|reference| reference.name == "refs/heads/main")
        .expect("main reference")
        .target;

    fixture.backend.reset_pack_gets();
    let generated = fixture
        .repository
        .generate_native_fetch_pack(
            &NativeFetch {
                wants: vec![want],
                common_haves: vec![fixture.root_commit],
                shallow: vec![fixture.root_commit],
                ..NativeFetch::default()
            },
            &CancellationToken::new(),
        )
        .await
        .expect("generate shallow fetch pack");

    assert_eq!(fixture.backend.pack_gets(), 1);
    assert!(generated.shallow_boundary().is_empty());
    let (packed_objects, _) = strict_pack_objects(generated.path(), &fixture.source_git_dir);
    assert!(packed_objects.contains(&want.to_string()));
    assert!(packed_objects.contains(&fixture.side_commit.to_string()));
    assert!(!packed_objects.contains(&fixture.root_commit.to_string()));
    assert!(!packed_objects.contains(&fixture.unreachable.to_string()));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn depth_clone_pack_declares_the_boundary_git_derives() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let want = fixture
        .repository
        .refs()
        .entries
        .iter()
        .find(|reference| reference.name == "refs/heads/main")
        .expect("main reference")
        .target;

    let generated = fixture
        .repository
        .generate_native_fetch_pack(
            &NativeFetch {
                wants: vec![want],
                deepen: Some(1),
                ..NativeFetch::default()
            },
            &CancellationToken::new(),
        )
        .await
        .expect("generate depth clone pack");

    assert_eq!(generated.shallow_boundary(), [want]);
    let (packed_objects, _) = strict_pack_objects(generated.path(), &fixture.source_git_dir);
    assert!(packed_objects.contains(&want.to_string()));
    assert!(!packed_objects.contains(&fixture.side_commit.to_string()));
    assert!(!packed_objects.contains(&fixture.root_commit.to_string()));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ref_delta_subset_pack_is_strict_and_contains_exactly_selected_objects() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let mut object_ids = fixture_object_ids(&fixture);
    object_ids.remove(0);

    let generated = fixture
        .repository
        .generate_pack(&object_ids, &CancellationToken::new())
        .await
        .expect("generate ref-delta subset pack");

    let (packed_objects, deltas) = strict_pack_objects(generated.path(), &fixture.source_git_dir);
    assert_eq!(
        packed_objects,
        object_ids
            .iter()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>()
    );
    assert!(deltas > 0, "REF delta payloads should be preserved");
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn subset_pack_generation_honors_response_limit() {
    let options = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_response_bytes: 1,
            ..OperationLimits::default()
        },
    )
    .expect("repository options");
    let fixture = publish(DeltaKind::Ofs, false, options).await;
    let mut object_ids = fixture_object_ids(&fixture);
    object_ids.pop().expect("fixture has objects");

    let error = fixture
        .repository
        .generate_pack(&object_ids, &CancellationToken::new())
        .await
        .expect_err("oversized subset pack must fail");

    assert!(contains_limit_exceeded(&error, "pack response bytes"));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_subset_pack_generation_stops_a_blocked_range_read() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let mut object_ids = fixture_object_ids(&fixture);
    object_ids.pop().expect("fixture has objects");
    let repository = fixture.repository.clone();
    let cancellation = CancellationToken::new();
    let task_cancellation = cancellation.clone();

    fixture.backend.block_next_pack_get();
    let task = tokio::spawn(async move {
        repository
            .generate_pack(&object_ids, &task_cancellation)
            .await
    });
    fixture.backend.wait_for_blocked_pack_get().await;
    cancellation.cancel();
    let error = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("cancelled subset generation returns promptly")
        .expect("pack task joins")
        .expect_err("cancelled subset generation fails");

    assert!(contains_cancelled(&error));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn subset_pack_generation_rejects_a_corrupt_packed_entry() {
    let fixture = publish(DeltaKind::Ref, true, RepositoryOptions::default()).await;

    let error = fixture
        .repository
        .generate_pack(&[fixture.target], &CancellationToken::new())
        .await
        .expect_err("corrupt selected entry must fail");

    assert!(
        contains_crc_mismatch(&error, fixture.target),
        "expected CRC mismatch for {}, got {error:?}",
        fixture.target
    );
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thin_subset_pack_uses_only_client_proven_delta_bases() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let base = fixture_ref_delta_base(&fixture);

    let generated = fixture
        .repository
        .generate_pack_with_bases(
            &[fixture.target],
            &[base],
            None,
            &[],
            None,
            &CancellationToken::new(),
        )
        .await
        .expect("generate thin subset pack");

    assert_eq!(generated.object_count(), 1);
    strict_thin_pack(generated.path(), &fixture.source_git_dir);
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delta_keeps_only_a_base_that_a_completed_closure_holds() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let base = fixture_ref_delta_base(&fixture);
    let name = "refs/heads/main".to_owned();
    let tips = BTreeMap::from([(name.clone(), fixture.target.to_string())]);

    for holds_base in [true, false] {
        let mut objects = vec![fixture.target.to_string()];
        objects.extend(holds_base.then(|| base.to_string()));
        let closures = BTreeMap::from([(name.clone(), objects)]);
        let none = "0".repeat(64);
        let index = GitVisibilityIndex::new(0, none.clone(), none, closures).expect("closures");
        let visibility = CapturedVisibility::new(fixture.store.clone(), index, &tips);
        let visibility = visibility.expect("captured closures");
        let wanted = visibility.closure(&name).expect("wanted closure");
        let completed = CompletedClosures::new(visibility, vec![wanted]);
        let generated = fixture
            .repository
            .generate_pack_with_bases(
                &[fixture.target],
                &[fixture.root_commit],
                Some(&completed),
                &[],
                None,
                &CancellationToken::new(),
            )
            .await
            .expect("generate thin subset pack");

        let pack = fs::read(generated.path()).expect("read generated pack");
        let entry = gix_pack::data::Entry::from_bytes(&pack[12..], 12, 20).expect("only entry");
        let is_kept = matches!(entry.header, Header::RefDelta { base_id } if base_id == base);
        assert_eq!(is_kept, holds_base);
        strict_thin_pack(generated.path(), &fixture.source_git_dir);
    }
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn incoming_thin_pack_resolves_bases_through_bounded_remote_reads() {
    use crab_git::incoming_pack::{BaseObject, ReceiveLimits, ScratchSpace, quarantine};

    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let base = fixture_ref_delta_base(&fixture);
    let cancel = CancellationToken::new();
    let generated = fixture
        .repository
        .generate_pack_with_bases(&[fixture.target], &[base], None, &[], None, &cancel)
        .await
        .expect("generate actual thin pack");
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancel)
        .await
        .expect("open base read operation");
    let handle = tokio::runtime::Handle::current();
    let incoming = tokio::task::spawn_blocking(move || {
        let root = tempfile::tempdir().expect("quarantine parent");
        let limits = ReceiveLimits {
            max_pack_bytes: 8 * 1024 * 1024,
            max_objects: 1000,
            max_object_bytes: 1024 * 1024,
            max_inflated_bytes: 16 * 1024 * 1024,
            max_delta_depth: 32,
        };
        let mut requested = Vec::new();
        let received = quarantine(
            fs::File::open(generated.path()).expect("incoming pack"),
            &ScratchSpace::new(root.path(), limits),
            limits,
            || cancel.is_cancelled(),
            |oid, _| {
                requested.push(*oid);
                let object = handle.block_on(operation.read_object(*oid))?;
                let base = BaseObject {
                    kind: object.kind,
                    data: object.data.to_vec(),
                };
                Ok(Some(base.into()))
            },
        );
        handle
            .block_on(operation.finish(Ok(())))
            .expect("close base operation");
        let incoming = received.expect("quarantine received pack");
        assert_eq!(requested, vec![base]);
        // The parent owns the quarantine; keep both alive until verification.
        (root, incoming)
    })
    .await
    .expect("receive worker");
    assert_eq!(
        incoming
            .1
            .read_object(&fixture.target)
            .expect("read quarantined object")
            .expect("target exists")
            .data,
        fixture.expected
    );
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn generated_pack_cache_reuses_one_verified_immutable_artifact() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let mut object_ids = fixture_object_ids(&fixture);
    object_ids.pop().expect("fixture has objects");
    let key = fixture
        .repository
        .generated_pack_cache_key([3; 32], &object_ids, false);

    let cold = fixture
        .repository
        .generate_pack_cached(&object_ids, key, &CancellationToken::new())
        .await
        .expect("generate and publish cached pack");
    fixture.backend.reset_pack_gets();
    fixture.backend.reset_generated_pack_descriptor_gets();
    let warm = fixture
        .repository
        .generate_pack_cached(&object_ids, key, &CancellationToken::new())
        .await
        .expect("load cached pack");

    assert_eq!(fixture.backend.generated_pack_descriptor_puts(), 1);
    assert_eq!(fixture.backend.pack_gets(), 1);
    assert_eq!(fixture.backend.generated_pack_descriptor_gets(), 1);
    assert_eq!(
        fs::read(cold.path()).expect("read cold pack"),
        fs::read(warm.path()).expect("read warm pack")
    );
    let (packed_objects, _) = strict_pack_objects(warm.path(), &fixture.source_git_dir);
    assert_eq!(
        packed_objects,
        object_ids
            .iter()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>()
    );
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn generated_pack_cache_rejects_corrupt_artifact_bytes() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let mut object_ids = fixture_object_ids(&fixture);
    object_ids.pop().expect("fixture has objects");
    let key = fixture
        .repository
        .generated_pack_cache_key([7; 32], &object_ids, false);
    fixture
        .repository
        .generate_pack_cached(&object_ids, key, &CancellationToken::new())
        .await
        .expect("publish cached pack");
    let prefix = fixture.layout.repo_path("generated-packs/v1/artifacts");
    let artifacts = fixture
        .backend
        .inner
        .list(Some(&prefix))
        .collect::<Vec<_>>()
        .await;
    let artifact = artifacts
        .into_iter()
        .next()
        .expect("generated artifact")
        .expect("artifact metadata")
        .location;
    let mut bytes = fixture
        .backend
        .inner
        .get(&artifact)
        .await
        .expect("read artifact")
        .bytes()
        .await
        .expect("collect artifact")
        .to_vec();
    bytes[12] ^= 1;
    fixture
        .backend
        .inner
        .put(&artifact, Bytes::from(bytes).into())
        .await
        .expect("corrupt artifact");

    let error = fixture
        .repository
        .generate_pack_cached(&object_ids, key, &CancellationToken::new())
        .await
        .expect_err("corrupt cached pack must fail closed");
    assert!(contains_corruption(
        &error,
        crab_remote_git::CorruptionStage::PackEntry
    ));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn generated_pack_cache_rejects_an_oversized_artifact() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let mut object_ids = fixture_object_ids(&fixture);
    object_ids.pop().expect("fixture has objects");
    let key = fixture
        .repository
        .generated_pack_cache_key([7; 32], &object_ids, false);
    fixture
        .repository
        .generate_pack_cached(&object_ids, key, &CancellationToken::new())
        .await
        .expect("publish cached pack");
    let prefix = fixture.layout.repo_path("generated-packs/v1/artifacts");
    let artifact = fixture
        .backend
        .inner
        .list(Some(&prefix))
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .next()
        .expect("generated artifact")
        .expect("artifact metadata")
        .location;
    let mut bytes = fixture
        .backend
        .inner
        .get(&artifact)
        .await
        .expect("read artifact")
        .bytes()
        .await
        .expect("collect artifact")
        .to_vec();
    bytes.extend_from_slice(b"oversized");
    fixture
        .backend
        .inner
        .put(&artifact, Bytes::from(bytes).into())
        .await
        .expect("replace artifact");

    let error = fixture
        .repository
        .generate_pack_cached(&object_ids, key, &CancellationToken::new())
        .await
        .expect_err("oversized cached pack must fail closed");
    assert!(matches!(
        error,
        Error::Storage(crab_storage::StorageError::CorruptObject { .. })
    ));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn generated_pack_cache_rejects_corrupt_request_descriptor() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let mut object_ids = fixture_object_ids(&fixture);
    object_ids.pop().expect("fixture has objects");
    let key = fixture
        .repository
        .generated_pack_cache_key([7; 32], &object_ids, false);
    fixture
        .repository
        .generate_pack_cached(&object_ids, key, &CancellationToken::new())
        .await
        .expect("publish cached pack");
    let prefix = fixture.layout.repo_path("generated-packs/v1/requests");
    let descriptors = fixture
        .backend
        .inner
        .list(Some(&prefix))
        .collect::<Vec<_>>()
        .await;
    let descriptor = descriptors
        .into_iter()
        .next()
        .expect("generated descriptor")
        .expect("descriptor metadata")
        .location;
    fixture
        .backend
        .inner
        .put(&descriptor, Bytes::from_static(b"{}").into())
        .await
        .expect("corrupt descriptor");

    let error = fixture
        .repository
        .generate_pack_cached(&object_ids, key, &CancellationToken::new())
        .await
        .expect_err("corrupt descriptor must fail closed");
    assert!(contains_corruption(
        &error,
        crab_remote_git::CorruptionStage::PackEntry
    ));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn generated_pack_cache_coalesces_runtimes_and_survives_waiter_cancellation() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let (second_repository, second_runtime) = reopen_fixture(&fixture).await;
    let lease_provider = Arc::new(TestGeneratedPackLeaseProvider::default());
    let first_repository = fixture
        .repository
        .clone()
        .with_generated_pack_lease_provider(lease_provider.clone());
    let second_repository = second_repository.with_generated_pack_lease_provider(lease_provider);
    let mut object_ids = fixture_object_ids(&fixture);
    object_ids.pop().expect("fixture has objects");
    let key = fixture
        .repository
        .generated_pack_cache_key([5; 32], &object_ids, false);
    let cancelled = CancellationToken::new();
    let first_objects = object_ids.clone();
    let first_cancellation = cancelled.clone();

    fixture.backend.block_next_pack_get();
    let first = tokio::spawn(async move {
        first_repository
            .generate_pack_cached(&first_objects, key, &first_cancellation)
            .await
    });
    fixture.backend.wait_for_blocked_pack_get().await;
    let second_objects = object_ids.clone();
    let second = tokio::spawn(async move {
        second_repository
            .generate_pack_cached(&second_objects, key, &CancellationToken::new())
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    cancelled.cancel();
    let error = tokio::time::timeout(Duration::from_secs(1), first)
        .await
        .expect("cancelled waiter returns promptly")
        .expect("cancelled waiter joins")
        .expect_err("cancelled waiter fails");
    assert!(contains_cancelled(&error));

    fixture.backend.release_blocked_pack_get();
    let generated = tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .expect("coalesced runtime completes")
        .expect("coalesced runtime joins")
        .expect("coalesced runtime receives pack");
    assert_eq!(generated.object_count() as usize, object_ids.len());
    assert_eq!(fixture.backend.generated_pack_descriptor_puts(), 1);
    assert_eq!(
        fixture
            .runtime
            .snapshot()
            .await
            .active_generated_pack_flights,
        0
    );
    assert_eq!(
        second_runtime
            .snapshot()
            .await
            .active_generated_pack_flights,
        0
    );
    fixture.runtime.shutdown().await;
    second_runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn request_bound_generated_pack_cache_plans_once_across_runtimes() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let (second_repository, second_runtime) = reopen_fixture(&fixture).await;
    let lease_provider = Arc::new(TestGeneratedPackLeaseProvider::default());
    let first_repository = fixture
        .repository
        .clone()
        .with_generated_pack_lease_provider(lease_provider.clone());
    let second_repository =
        second_repository.with_generated_pack_lease_provider(lease_provider.clone());
    let object_ids = fixture_object_ids(&fixture);
    let key = fixture
        .repository
        .generated_pack_request_cache_key([11; 32], [12; 32]);
    let producer_polls = Arc::new(AtomicUsize::new(0));
    let producer_started = Arc::new(Notify::new());
    let release_producer = Arc::new(Notify::new());

    let first_objects = object_ids.clone();
    let first_polls = Arc::clone(&producer_polls);
    let first_producer_repository = first_repository.clone();
    let first_started = Arc::clone(&producer_started);
    let first_release = Arc::clone(&release_producer);
    let warm_repository = first_repository.clone();
    let first = tokio::spawn(async move {
        first_repository
            .generate_pack_request_cached(
                key,
                |cancellation| async move {
                    first_polls.fetch_add(1, Ordering::SeqCst);
                    first_started.notify_one();
                    tokio::select! {
                        () = cancellation.cancelled() => return Err(crab_remote_git::Error::Cancelled),
                        () = first_release.notified() => {}
                    }
                    first_producer_repository
                        .generate_pack(&first_objects, &cancellation)
                        .await
                },
                &CancellationToken::new(),
            )
            .await
    });
    producer_started.notified().await;

    let second_objects = object_ids.clone();
    let second_polls = Arc::clone(&producer_polls);
    let second_producer_repository = second_repository.clone();
    let second = tokio::spawn(async move {
        second_repository
            .generate_pack_request_cached(
                key,
                |cancellation| async move {
                    second_polls.fetch_add(1, Ordering::SeqCst);
                    second_producer_repository
                        .generate_pack(&second_objects, &cancellation)
                        .await
                },
                &CancellationToken::new(),
            )
            .await
    });
    lease_provider.wait_for_held_attempt().await;
    assert_eq!(producer_polls.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(lease_provider.held_attempts.load(Ordering::SeqCst), 1);

    release_producer.notify_one();
    let first_pack = first
        .await
        .expect("first request joins")
        .expect("first request receives pack");
    let second_pack = second
        .await
        .expect("second request joins")
        .expect("second request receives pack");

    assert_eq!(producer_polls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.generated_pack_descriptor_puts(), 1);
    assert_eq!(first_pack.object_count(), second_pack.object_count());
    assert_eq!(
        fs::read(first_pack.path()).expect("read first pack"),
        fs::read(second_pack.path()).expect("read second pack")
    );
    // Exhaust the storage helper's retry budget once. The generated-pack wait
    // boundary must keep retrying instead of failing the whole fanout request.
    fixture.backend.throttle_generated_pack_descriptor_gets(6);
    let warm_pack = warm_repository
        .generate_pack_request_cached(
            key,
            |_| async {
                Err::<crab_remote_git::GeneratedPack, _>("warm cache hit polled its producer")
            },
            &CancellationToken::new(),
        )
        .await
        .expect("warm request receives cached pack");
    assert_eq!(warm_pack.object_count(), first_pack.object_count());
    assert_eq!(lease_provider.read_admissions.load(Ordering::SeqCst), 2);
    assert_eq!(lease_provider.read_releases.load(Ordering::SeqCst), 2);
    fixture.runtime.shutdown().await;
    second_runtime.shutdown().await;
}

#[derive(Default)]
struct TestGeneratedPackLeaseProvider {
    lease: Arc<Mutex<()>>,
    held_attempts: AtomicUsize,
    held_notify: Notify,
    read_admissions: AtomicUsize,
    read_releases: Arc<AtomicUsize>,
}

impl TestGeneratedPackLeaseProvider {
    async fn wait_for_held_attempt(&self) {
        loop {
            let notified = self.held_notify.notified();
            if self.held_attempts.load(Ordering::SeqCst) > 0 {
                return;
            }
            notified.await;
        }
    }
}

struct TestGeneratedPackLease {
    _guard: OwnedMutexGuard<()>,
}

impl GeneratedPackLeaseProvider for TestGeneratedPackLeaseProvider {
    fn try_acquire<'a>(
        &'a self,
        _resource: &'a str,
        _ttl: Duration,
    ) -> futures_util::future::BoxFuture<
        'a,
        std::result::Result<GeneratedPackLeaseAttempt, GeneratedPackLeaseError>,
    > {
        let lease = Arc::clone(&self.lease);
        Box::pin(async move {
            Ok(match lease.try_lock_owned() {
                Ok(guard) => {
                    GeneratedPackLeaseAttempt::Acquired(Box::new(TestGeneratedPackLease {
                        _guard: guard,
                    }))
                }
                Err(_) => {
                    self.held_attempts.fetch_add(1, Ordering::SeqCst);
                    self.held_notify.notify_waiters();
                    GeneratedPackLeaseAttempt::Held {
                        retry_after: Duration::from_secs(1),
                    }
                }
            })
        })
    }

    fn acquire_read<'a>(
        &'a self,
        _cancellation: &'a CancellationToken,
        _max_wait: Duration,
    ) -> futures_util::future::BoxFuture<
        'a,
        std::result::Result<Box<dyn GeneratedPackLease>, GeneratedPackLeaseError>,
    > {
        Box::pin(async {
            self.read_admissions.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(TestGeneratedPackReadPermit {
                releases: Arc::clone(&self.read_releases),
            }) as Box<dyn GeneratedPackLease>)
        })
    }
}

struct TestGeneratedPackReadPermit {
    releases: Arc<AtomicUsize>,
}

impl GeneratedPackLease for TestGeneratedPackReadPermit {
    fn renew(
        &mut self,
    ) -> futures_util::future::BoxFuture<'_, std::result::Result<(), GeneratedPackLeaseError>> {
        Box::pin(async { Ok(()) })
    }

    fn release(
        self: Box<Self>,
    ) -> futures_util::future::BoxFuture<'static, std::result::Result<(), GeneratedPackLeaseError>>
    {
        Box::pin(async move {
            self.releases.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

impl GeneratedPackLease for TestGeneratedPackLease {
    fn renew(
        &mut self,
    ) -> futures_util::future::BoxFuture<'_, std::result::Result<(), GeneratedPackLeaseError>> {
        Box::pin(async { Ok(()) })
    }

    fn release(
        self: Box<Self>,
    ) -> futures_util::future::BoxFuture<'static, std::result::Result<(), GeneratedPackLeaseError>>
    {
        Box::pin(async move {
            drop(self);
            Ok(())
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn generated_pack_cache_key_binds_authorization_selection_and_pack_mode() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let first = fixture.target;
    let second = fixture.root_commit;
    let key = |authorization, objects: &[gix_hash::ObjectId], thin_pack| {
        fixture
            .repository
            .generated_pack_cache_key(authorization, objects, thin_pack)
    };

    let base = key([1; 32], &[first], false);
    assert_ne!(base, key([9; 32], &[first], false));
    assert_ne!(base, key([1; 32], &[first], true));
    assert_ne!(base, key([1; 32], &[first, second], false));
    let error = fixture
        .repository
        .generate_pack_cached(&[second], base, &CancellationToken::new())
        .await
        .expect_err("cache key cannot be reused for another selection");
    assert!(matches!(error, Error::InternalInvariant { .. }));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn public_api_opens_resolves_snapshots_lists_and_reads_without_a_filesystem() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let revision = Revision::Reference("main".to_owned());
        let resolved = fixture.repository.resolve(&revision, &operation).await?;
        let snapshot = fixture.repository.snapshot(&revision, &operation).await?;
        let page = snapshot
            .list_directory(&GitPath::root(), &PageRequest::new(10, None)?, &operation)
            .await?;
        assert_eq!(resolved.commit, snapshot.commit_oid());
        assert_eq!(page.items.len(), 10);
        let blob = snapshot.read_blob(&fixture.target_path, &operation).await?;
        assert_eq!(blob.bytes.as_ref(), fixture.expected);
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn recursive_tree_listing_reads_metadata_without_blob_bodies() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Tree, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let revision = snapshot.commit_oid().to_string();
        let entries = snapshot
            .list_tree_recursive(&GitPath::root(), &operation)
            .await?;
        let mut actual = entries
            .iter()
            .map(|entry| entry.path.as_bytes().to_vec())
            .collect::<Vec<_>>();
        let mut expected = git(
            &[
                "--git-dir",
                path(&fixture.source_git_dir),
                "ls-tree",
                "-r",
                "-t",
                "--full-tree",
                "--name-only",
                "-z",
                &revision,
            ],
            None,
        )
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
        actual.sort();
        expected.sort();
        assert_eq!(actual, expected);
        assert!(entries.iter().any(|entry| {
            entry.path == fixture.target_path
                && entry.kind == EntryKind::Blob
                && entry.size.is_none()
        }));
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recursive_subtree_listing_skips_unrelated_siblings() {
    // The root holds over a thousand flat entries, which this budget rejects.
    let options = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_entries: 64,
            ..OperationLimits::default()
        },
    )
    .expect("repository options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Tree, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let directory = GitPath::new(Bytes::from_static(b"dir"))?;
        snapshot.list_tree_recursive(&directory, &operation).await
    }
    .await;
    let entries = operation.finish(result).await.expect("subtree listing");
    assert_eq!(
        entries
            .iter()
            .map(|entry| (entry.path.as_bytes(), entry.kind))
            .collect::<Vec<_>>(),
        [
            (b"dir/nested".as_slice(), EntryKind::Tree),
            (b"dir/nested/deep.txt".as_slice(), EntryKind::Blob),
        ]
    );
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bounded_tree_listing_seeks_late_prefixes_without_a_full_tree_scan() {
    let options = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_entries: 64,
            ..OperationLimits::default()
        },
    )
    .expect("repository options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let cancellation = CancellationToken::new();
    let exhaustive = fixture
        .repository
        .operation(OperationKind::Tree, &cancellation)
        .await
        .expect("exhaustive operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &exhaustive)
        .await
        .expect("snapshot");
    let result = snapshot
        .list_tree_recursive(&GitPath::root(), &exhaustive)
        .await;
    let error = exhaustive
        .finish(result)
        .await
        .expect_err("full traversal must exhaust the deliberately small budget");
    assert!(matches!(
        error,
        Error::LimitExceeded {
            limit: "entries",
            ..
        }
    ));

    let operation = fixture
        .repository
        .operation(OperationKind::Tree, &cancellation)
        .await
        .expect("bounded operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &operation)
        .await
        .expect("snapshot");
    let first = snapshot
        .list_tree_blobs(
            &TreeListingRequest::new(Bytes::from_static(b"flat-09"), None, None, 7)
                .expect("first request"),
            &operation,
        )
        .await
        .expect("first page");
    assert!(first.has_more);
    assert_eq!(
        first
            .items
            .iter()
            .map(|item| item.path().to_vec())
            .collect::<Vec<_>>(),
        (900..907)
            .map(|index| format!("flat-{index:04}.txt"))
            .map(String::into_bytes)
            .collect::<Vec<_>>()
    );
    let after = Bytes::copy_from_slice(first.items.last().expect("last item").path());
    let second = snapshot
        .list_tree_blobs(
            &TreeListingRequest::new(Bytes::from_static(b"flat-09"), Some(after), None, 7)
                .expect("second request"),
            &operation,
        )
        .await
        .expect("second page");
    assert!(second.has_more);
    assert_eq!(
        second
            .items
            .iter()
            .map(|item| item.path().to_vec())
            .collect::<Vec<_>>(),
        (907..914)
            .map(|index| format!("flat-{index:04}.txt"))
            .map(String::into_bytes)
            .collect::<Vec<_>>()
    );
    operation.finish(Ok(())).await.expect("finish operation");

    let grouped = fixture
        .repository
        .operation(OperationKind::Tree, &cancellation)
        .await
        .expect("grouped operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &grouped)
        .await
        .expect("snapshot");
    let page = snapshot
        .list_tree_blobs(
            &TreeListingRequest::new(Bytes::from_static(b"ordered/"), None, Some(b'/'), 10)
                .expect("grouped request"),
            &grouped,
        )
        .await
        .expect("grouped page");
    assert!(!page.has_more);
    assert_eq!(
        page.items
            .iter()
            .map(TreeListingItem::path)
            .collect::<Vec<_>>(),
        vec![
            b"ordered/item.ext".as_slice(),
            b"ordered/item/".as_slice(),
            b"ordered/item0".as_slice(),
            b"ordered/\xfe.ext".as_slice(),
            b"ordered/\xfe/".as_slice(),
            b"ordered/\xfe0".as_slice(),
        ]
    );
    grouped.finish(Ok(())).await.expect("finish operation");
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn visibility_rebuild_batches_remote_object_reads() {
    let options = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_storage_requests: 30,
            ..OperationLimits::default()
        },
    )
    .expect("repository options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    fixture.backend.reset_pack_gets();

    let index = fixture
        .repository
        .rebuild_visibility_index(&CancellationToken::new())
        .await
        .expect("rebuild visibility");

    assert_eq!(index.ref_count(), fixture.repository.refs().entries.len());
    let pack_gets = fixture.backend.pack_gets();
    assert!(
        pack_gets <= 14,
        "visibility reconstruction performed {pack_gets} pack reads"
    );
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_paths_preserve_modes_and_never_follow_links_or_gitlinks() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;

        let root = snapshot
            .entry(&GitPath::root(), &operation)
            .await?
            .expect("root entry");
        assert_eq!((root.mode, root.kind), (EntryMode::Tree, EntryKind::Tree));

        let executable_path = GitPath::new(Bytes::from_static(b"run.sh"))?;
        let executable = snapshot
            .entry(&executable_path, &operation)
            .await?
            .expect("executable entry");
        assert_eq!(executable.mode, EntryMode::Executable);
        assert_eq!(
            snapshot
                .read_blob(&executable_path, &operation)
                .await?
                .bytes,
            Bytes::from_static(b"#!/bin/sh\necho crab\n")
        );

        let symlink_path = GitPath::new(Bytes::from_static(b"link"))?;
        let symlink = snapshot.symlink(&symlink_path, &operation).await?;
        assert_eq!(symlink.entry.mode, EntryMode::Symlink);
        assert_eq!(symlink.target, Bytes::from_static(b"dir/nested/deep.txt"));

        let module_path = GitPath::new(Bytes::from_static(b"module"))?;
        let module = snapshot.submodule(&module_path, &operation).await?;
        assert_eq!(module.entry.mode, EntryMode::Submodule);
        assert_eq!(module.commit, module.entry.oid);

        let deep_path = GitPath::new(Bytes::from_static(b"dir/nested/deep.txt"))?;
        assert_eq!(
            snapshot.read_blob(&deep_path, &operation).await?.bytes,
            Bytes::from_static(b"deep content\n")
        );
        let non_utf8_path = GitPath::new(Bytes::from_static(b"\xff.txt"))?;
        assert_eq!(
            snapshot
                .entry(&non_utf8_path, &operation)
                .await?
                .expect("non-UTF-8 entry")
                .path
                .as_bytes(),
            b"\xff.txt"
        );
        let dot_path = GitPath::new(Bytes::from_static(b".."))?;
        assert!(
            snapshot
                .read_blob(&dot_path, &operation)
                .await?
                .bytes
                .is_empty()
        );
        assert!(
            snapshot
                .entry(&GitPath::new(Bytes::from_static(b"missing"))?, &operation)
                .await?
                .is_none()
        );
        let invalid_deep = GitPath::new(Bytes::from_static(b"run.sh/child"))?;
        assert!(matches!(
            snapshot.entry(&invalid_deep, &operation).await,
            Err(Error::PathComponentNotTree {
                actual: EntryKind::Blob
            })
        ));
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn directory_pages_preserve_git_order_for_shared_file_and_tree_prefixes() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Tree, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let revision = format!("{}:ordered", snapshot.commit_oid());
        let expected = git(
            &[
                "--git-dir",
                path(&fixture.source_git_dir),
                "ls-tree",
                "--name-only",
                "-z",
                &revision,
            ],
            None,
        )
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
        let directory = GitPath::new(Bytes::from_static(b"ordered"))?;
        for metadata in [DirectoryMetadata::None, DirectoryMetadata::BlobSizes] {
            for limit in [1, 2, 3] {
                let mut cursor = None;
                let mut names = Vec::new();
                for _ in 0..=expected.len() {
                    let request = PageRequest::new(limit, cursor.take())?;
                    let page = snapshot
                        .list_directory_with_metadata(&directory, &request, metadata, &operation)
                        .await?;
                    names.extend(
                        page.items
                            .iter()
                            .map(|entry| entry.path.file_name().expect("child name").to_vec()),
                    );
                    cursor = page.next;
                    if cursor.is_none() {
                        break;
                    }
                }
                assert_eq!(
                    (&names, cursor.is_none()),
                    (&expected, true),
                    "metadata={metadata:?}, page size={limit}"
                );
            }
        }
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn directory_pages_charge_results_and_cursor_work_without_unused_capacity() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Snapshot, &cancellation)
        .await
        .expect("snapshot operation");
    let result = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &operation)
        .await;
    let snapshot = operation.finish(result).await.expect("snapshot");
    let expected = git(
        &[
            "--git-dir",
            path(&fixture.source_git_dir),
            "ls-tree",
            "--name-only",
            "-z",
            &snapshot.commit_oid().to_string(),
        ],
        None,
    )
    .split(|byte| *byte == 0)
    .filter(|name| !name.is_empty())
    .map(<[u8]>::to_vec)
    .collect::<Vec<_>>();
    let operation = fixture
        .repository
        .operation_with_limits(
            OperationKind::Tree,
            &cancellation,
            OperationLimits {
                max_entries: expected.len() as u64 + 128,
                ..Default::default()
            },
        )
        .await
        .expect("bounded operation");
    let result = async {
        let mut cursor = None;
        let mut names = Vec::new();
        loop {
            let page = snapshot
                .list_directory(
                    &GitPath::root(),
                    &PageRequest::new(1_024, cursor)?,
                    &operation,
                )
                .await?;
            names.extend(
                page.items
                    .iter()
                    .map(|entry| entry.path.file_name().expect("child name").to_vec()),
            );
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(names, expected);
        assert!(matches!(
            snapshot
                .list_directory(
                    &GitPath::root(),
                    &PageRequest::new(1_024, None)?,
                    &operation,
                )
                .await,
            Err(Error::LimitExceeded {
                limit: "entries",
                ..
            })
        ));
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn directory_cursor_binds_raw_path_tree_commit_and_page_shape() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let raw_path = GitPath::new(Bytes::from_static(b"raw"))?;
        let first = snapshot
            .list_directory(&raw_path, &PageRequest::new(1, None)?, &operation)
            .await?;
        assert_eq!(first.items[0].path.file_name(), Some(b"\xfe".as_slice()));
        let encoded = first.next.expect("continuation cursor");
        let decoded = PageCursor::from_bytes(Bytes::copy_from_slice(encoded.as_bytes()))?;
        let second = snapshot
            .list_directory(
                &raw_path,
                &PageRequest::new(1, Some(decoded.clone()))?,
                &operation,
            )
            .await?;
        assert_eq!(second.items[0].path.file_name(), Some(b"\xff".as_slice()));

        let mut absent_name = encoded.as_bytes().to_vec();
        *absent_name.last_mut().expect("cursor name") = 0xfd;
        let absent_name = PageCursor::from_bytes(Bytes::from(absent_name))?;
        let absent_entry = snapshot
            .list_directory(
                &raw_path,
                &PageRequest::new(1, Some(absent_name))?,
                &operation,
            )
            .await;
        assert!(matches!(
            absent_entry,
            Err(Error::InvalidCursor {
                reason: CursorError::ContextMismatch
            })
        ));

        let wrong_shape = snapshot
            .list_directory(
                &raw_path,
                &PageRequest::new(2, Some(decoded.clone()))?,
                &operation,
            )
            .await;
        assert!(matches!(
            wrong_shape,
            Err(Error::InvalidCursor {
                reason: CursorError::ContextMismatch
            })
        ));
        let wrong_path = snapshot
            .list_directory(
                &GitPath::root(),
                &PageRequest::new(1, Some(decoded))?,
                &operation,
            )
            .await;
        assert!(matches!(
            wrong_path,
            Err(Error::InvalidCursor {
                reason: CursorError::ContextMismatch
            })
        ));
        let malformed = PageCursor::from_bytes(Bytes::from_static(b"not-a-cursor"));
        assert!(matches!(
            malformed,
            Err(Error::InvalidCursor {
                reason: CursorError::Malformed
            })
        ));
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn content_metadata_distinguishes_git_and_logical_representations() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let crab = snapshot
            .blob_metadata(
                &GitPath::new(Bytes::from_static(b"crab.pointer"))?,
                &operation,
            )
            .await?;
        assert_eq!(crab.classification, ContentClassification::CrabPointer);
        assert_eq!(crab.logical_size, Some(4_294_967_296));
        assert!(crab.git_size < 256);
        assert_eq!(
            (crab.mode, crab.kind),
            (EntryMode::Regular, EntryKind::Blob)
        );

        let lfs = snapshot
            .blob_metadata(
                &GitPath::new(Bytes::from_static(b"lfs.pointer"))?,
                &operation,
            )
            .await?;
        assert_eq!(lfs.classification, ContentClassification::LfsPointer);
        assert_eq!(lfs.logical_size, Some(8_589_934_592));

        let empty = snapshot
            .blob_metadata(&GitPath::new(Bytes::from_static(b"empty"))?, &operation)
            .await?;
        assert_eq!(empty.classification, ContentClassification::OrdinaryGit);
        assert_eq!((empty.git_size, empty.logical_size), (0, Some(0)));
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn directory_content_matches_point_reads_and_reuses_metadata_without_pack_windows() {
    let fixture = publish_with_runtime(
        DeltaKind::Ref,
        false,
        RepositoryOptions::default(),
        RuntimeOptions {
            max_object_cache_entries: 0,
            ..RuntimeOptions::default()
        },
    )
    .await;
    fixture.runtime.disable_pack_windows();
    let cancellation = CancellationToken::new();
    let mut first = None;
    for _ in 0..2 {
        let operation = fixture
            .repository
            .operation(OperationKind::Tree, &cancellation)
            .await
            .unwrap();
        let result = async {
            let snapshot = fixture
                .repository
                .snapshot(&Revision::Reference("main".to_owned()), &operation)
                .await?;
            fixture.backend.reset_pack_gets();
            let result = snapshot
                .list_directory_content(
                    &GitPath::root(),
                    &PageRequest::new(2000, None)?,
                    &operation,
                )
                .await?;
            let reads = fixture.backend.pack_gets();
            if let Some(first) = &first {
                assert_eq!(reads, 0);
                assert_eq!(&result.items, first);
            } else {
                assert!(
                    reads > 0 && reads < 100,
                    "repeated entries must share lookup work: {reads}"
                );
                for (entry, metadata) in &result.items {
                    if matches!(entry.kind, EntryKind::Blob | EntryKind::Symlink) {
                        if !entry.path.as_bytes().starts_with(b"flat-") {
                            assert_eq!(
                                *metadata,
                                Some(snapshot.blob_metadata(&entry.path, &operation).await?)
                            );
                        } else {
                            assert_eq!(metadata.unwrap().logical_size, Some(0));
                        }
                    } else {
                        assert!(metadata.is_none());
                    }
                }
                first = Some(result.items);
            }
            Ok(())
        }
        .await;
        operation.finish(result).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn directory_reads_are_immediate_and_metadata_is_page_bounded() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    fixture.runtime.disable_pack_windows();
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        fixture.backend.reset_pack_gets();
        let root = snapshot
            .list_directory(
                &GitPath::root(),
                &PageRequest::new(1_000, None)?,
                &operation,
            )
            .await?;
        let root_reads = fixture.backend.pack_gets();
        assert_eq!(root.items.len(), 1_000);
        assert!(root.next.is_some());
        assert!(root.items.iter().all(|entry| entry.size.is_none()));
        assert!(root_reads < 16, "listing recursively fetched descendants");

        let raw_path = GitPath::new(Bytes::from_static(b"raw"))?;
        fixture.backend.reset_pack_gets();
        let plain = snapshot
            .list_directory(&raw_path, &PageRequest::new(3, None)?, &operation)
            .await?;
        let plain_reads = fixture.backend.pack_gets();
        assert!(plain.items.iter().all(|entry| entry.size.is_none()));

        fixture.backend.reset_pack_gets();
        let metadata = snapshot
            .list_directory_with_metadata(
                &raw_path,
                &PageRequest::new(3, None)?,
                DirectoryMetadata::BlobSizes,
                &operation,
            )
            .await?;
        let metadata_reads = fixture.backend.pack_gets();
        assert!(metadata.items.iter().all(|entry| entry.size == Some(9)));
        assert!(plain_reads > 0);
        // Tree read-ahead may already retain the one shared blob body.
        assert!(metadata_reads <= 1);
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn metadata_batch_concurrency_is_bounded_by_aggregate_byte_limits() {
    let object_limits = ObjectLimits::default();
    let operation_limits = OperationLimits {
        max_fetched_bytes: object_limits.max_packed_entry_bytes * 2,
        max_inflated_bytes: object_limits.max_inflated_entry_bytes * 2,
        ..OperationLimits::default()
    };
    let options = RepositoryOptions::new(object_limits, operation_limits).expect("valid limits");
    let runtime_options = RuntimeOptions {
        max_origin_concurrency: 64,
        ..RuntimeOptions::default()
    };
    let fixture = publish_with_runtime(DeltaKind::Ref, false, options, runtime_options).await;
    fixture.runtime.disable_pack_windows();
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        snapshot
            .list_directory(&GitPath::root(), &PageRequest::new(40, None)?, &operation)
            .await?;

        fixture.backend.reset_pack_gets();
        fixture.backend.reset_pack_activity();
        fixture.backend.slow_pack_gets();
        let page = snapshot
            .list_directory_with_metadata(
                &GitPath::root(),
                &PageRequest::new(40, None)?,
                DirectoryMetadata::BlobSizes,
                &operation,
            )
            .await?;

        assert!(
            page.items
                .iter()
                .filter(|entry| entry.size.is_some())
                .count()
                > 16
        );
        // Coalescing can complete the page through one range lane; the
        // aggregate byte limit still caps the number of concurrent lanes.
        assert!((1..=2).contains(&fixture.backend.max_active_pack_gets()));
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
    assert_runtime_is_within_configured_bounds(&fixture.runtime, runtime_options).await;
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_ref_delta_from_object_store_ranges() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let bytes = read_target(&fixture).await.expect("read REF delta");
    assert_eq!(bytes.as_ref(), fixture.expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn capped_read_checks_the_final_delta_size_and_verifies_eligible_bytes() {
    for kind in [DeltaKind::Ref, DeltaKind::Ofs] {
        let fixture = publish(kind, false, RepositoryOptions::default()).await;
        let cancellation = CancellationToken::new();
        let operation = fixture
            .repository
            .operation(OperationKind::Content, &cancellation)
            .await
            .unwrap();
        let maximum = fixture.expected.len() as u64;
        fixture.backend.reset_pack_gets();
        let result = async {
            let oversized = operation
                .read_object_at_most(fixture.target, maximum - 1)
                .await?;
            assert!(oversized.is_none());
            assert_eq!(
                fixture.backend.pack_gets(),
                1,
                "oversized delta opened its base"
            );
            let object = operation
                .read_object_at_most(fixture.target, maximum)
                .await?;
            assert_eq!(object.unwrap().data.as_ref(), fixture.expected);
            fixture.backend.reset_pack_gets();
            assert!(
                operation
                    .read_object_at_most(fixture.target, maximum - 1)
                    .await?
                    .is_none()
            );
            assert_eq!(fixture.backend.pack_gets(), 0);
            Ok(())
        }
        .await;
        operation.finish(result).await.unwrap();
        fixture.runtime.shutdown().await;
    }

    let fixture = publish(DeltaKind::Ref, true, RepositoryOptions::default()).await;
    let operation = fixture
        .repository
        .operation(OperationKind::Content, &CancellationToken::new())
        .await
        .unwrap();
    let read = operation.read_object_at_most(fixture.target, 0).await;
    assert!(matches!(
        operation.finish(read).await,
        Err(Error::PackedEntryCrcMismatch { .. })
    ));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_cold_blob_reads_are_single_flight_and_warm_reads_hit_cache() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    fixture.runtime.disable_pack_windows();
    let setup_cancellation = CancellationToken::new();
    let setup_operation = fixture
        .repository
        .operation(OperationKind::Repository, &setup_cancellation)
        .await
        .expect("setup operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &setup_operation)
        .await
        .expect("snapshot");
    snapshot
        .entry(&fixture.base_path, &setup_operation)
        .await
        .expect("warm base path");
    setup_operation.finish(Ok(())).await.expect("finish setup");

    // A verified base blob isolates packed-entry single-flight. Delta reads
    // finish reconstruction after the shared packed entry is released.
    let mut operations = Vec::new();
    for _ in 0..16 {
        operations.push(
            fixture
                .repository
                .operation(OperationKind::Repository, &CancellationToken::new())
                .await
                .expect("concurrent operation"),
        );
    }
    fixture.backend.reset_pack_gets();
    let concurrent_snapshot = snapshot.clone();
    let concurrent_path = fixture.base_path.clone();
    let concurrent_expected = fixture.base_expected.clone();
    let reads_path = concurrent_path.clone();
    let reads = operations.into_iter().map(move |operation| {
        let snapshot = concurrent_snapshot.clone();
        let path = reads_path.clone();
        async move {
            let result = snapshot
                .read_blob(&path, &operation)
                .await
                .map(|blob| blob.bytes);
            operation.finish(result).await
        }
    });
    // Hold the first origin read open so every waiter observes the same
    // in-flight entry instead of relying on scheduler timing for coalescing.
    fixture.backend.block_next_pack_get();
    let reads_task = tokio::spawn(async move { futures_util::future::join_all(reads).await });
    fixture.backend.wait_for_blocked_pack_get().await;
    fixture.backend.release_blocked_pack_get();
    let results = reads_task.await.expect("concurrent reads join");
    for result in results {
        assert_eq!(
            result.expect("concurrent read").as_ref(),
            concurrent_expected
        );
    }
    let cold_reads = fixture.backend.pack_gets();
    assert!(cold_reads > 0);
    assert!(cold_reads < 16, "cold reads were not coalesced");

    fixture.backend.reset_pack_gets();
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("warm operation");
    let warm_path = concurrent_path.clone();
    let warm = snapshot
        .read_blob(&warm_path, &operation)
        .await
        .map(|blob| blob.bytes);
    assert_eq!(
        operation.finish(warm).await.expect("warm read").as_ref(),
        concurrent_expected
    );
    assert_eq!(fixture.backend.pack_gets(), 0);
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_blob_read_does_not_inherit_another_operations_budget_failure() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    fixture.runtime.disable_pack_windows();
    let setup = fixture
        .repository
        .operation(OperationKind::Repository, &CancellationToken::new())
        .await
        .unwrap();
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".into()), &setup)
        .await
        .unwrap();
    snapshot.entry(&fixture.base_path, &setup).await.unwrap();
    setup.finish(Ok(())).await.unwrap();
    let tight = fixture
        .repository
        .operation_with_limits(
            OperationKind::Repository,
            &CancellationToken::new(),
            OperationLimits {
                max_inflated_bytes: 1,
                ..OperationLimits::default()
            },
        )
        .await
        .unwrap();
    let generous = fixture
        .repository
        .operation(OperationKind::Repository, &CancellationToken::new())
        .await
        .unwrap();
    fixture.backend.reset_pack_gets();
    fixture.backend.block_next_pack_get();
    let first_snapshot = snapshot.clone();
    let first_path = fixture.base_path.clone();
    let first = tokio::spawn(async move {
        let result = first_snapshot.read_blob(&first_path, &tight).await;
        tight.finish(result).await
    });
    tokio::time::timeout(
        Duration::from_secs(2),
        fixture.backend.wait_for_blocked_pack_get(),
    )
    .await
    .unwrap();
    let second_read = async {
        let result = snapshot.read_blob(&fixture.base_path, &generous).await;
        generous.finish(result).await
    };
    tokio::pin!(second_read);
    // Keep the producer blocked while the second operation enters the read.
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut second_read)
            .await
            .is_err()
    );
    fixture.backend.release_blocked_pack_get();
    let first = first.await.unwrap().unwrap_err();
    let second = tokio::time::timeout(Duration::from_secs(2), &mut second_read)
        .await
        .unwrap();
    fixture.runtime.shutdown().await;
    assert_eq!(fixture.backend.pack_gets(), 1);
    assert!(contains_limit_exceeded(&first, "inflated bytes"));
    assert_eq!(
        second
            .expect("independent budget permits the shared blob")
            .bytes
            .as_ref(),
        fixture.base_expected
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn disabled_caches_preserve_canonical_read_results() {
    let runtime_options = RuntimeOptions {
        max_object_cache_entries: 0,
        max_object_cache_bytes: 0,
        max_pack_index_cache_entries: 0,
        max_pack_index_cache_bytes: 0,
        max_parsed_cache_entries: 0,
        max_parsed_cache_bytes: 0,
        max_negative_cache_entries: 0,
        max_negative_cache_bytes: 0,
        negative_cache_ttl: Duration::ZERO,
        ..RuntimeOptions::default()
    };
    let fixture = publish_with_runtime(
        DeltaKind::Ref,
        false,
        RepositoryOptions::default(),
        runtime_options,
    )
    .await;
    assert_eq!(
        read_target(&fixture).await.expect("first read").as_ref(),
        fixture.expected
    );
    fixture.backend.reset_pack_gets();
    assert_eq!(
        read_target(&fixture).await.expect("second read").as_ref(),
        fixture.expected
    );
    assert!(fixture.backend.pack_gets() > 0);
    assert_runtime_is_within_configured_bounds(&fixture.runtime, runtime_options).await;
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn object_cache_eviction_reconstructs_the_same_verified_bytes() {
    let runtime_options = RuntimeOptions {
        max_object_cache_entries: 1,
        max_object_cache_bytes: 128 * 1024,
        ..RuntimeOptions::default()
    };
    let fixture = publish_with_runtime(
        DeltaKind::RefShared,
        false,
        RepositoryOptions::default(),
        runtime_options,
    )
    .await;
    fixture.runtime.disable_pack_windows();
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &operation)
        .await
        .expect("snapshot");
    let first_path = &fixture.blob_paths[0].0;
    let first_expected = &fixture.blob_paths[0].1;
    let second_path = &fixture.blob_paths[1].0;
    assert_eq!(
        snapshot
            .read_blob(first_path, &operation)
            .await
            .expect("first blob")
            .bytes
            .as_ref(),
        first_expected
    );
    snapshot
        .read_blob(second_path, &operation)
        .await
        .expect("evict with second blob");
    fixture.backend.reset_pack_gets();
    assert_eq!(
        snapshot
            .read_blob(first_path, &operation)
            .await
            .expect("reconstructed first blob")
            .bytes
            .as_ref(),
        first_expected
    );
    assert!(fixture.backend.pack_gets() > 0);
    operation.finish(Ok(())).await.expect("finish operation");
    assert_runtime_is_within_configured_bounds(&fixture.runtime, runtime_options).await;
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn distinct_delta_objects_share_one_cold_base_fetch() {
    let fixture = publish(DeltaKind::RefShared, false, RepositoryOptions::default()).await;
    fixture.runtime.disable_pack_windows();
    let [(first_path, first_expected), (second_path, second_expected)] =
        fixture.shared_paths.clone().expect("shared-base paths");
    let setup_cancellation = CancellationToken::new();
    let setup = fixture
        .repository
        .operation(OperationKind::Repository, &setup_cancellation)
        .await
        .expect("setup operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &setup)
        .await
        .expect("snapshot");
    snapshot
        .entry(&first_path, &setup)
        .await
        .expect("warm root tree");
    setup.finish(Ok(())).await.expect("finish setup");

    let first_cancellation = CancellationToken::new();
    let first_operation = fixture
        .repository
        .operation(OperationKind::Repository, &first_cancellation)
        .await
        .expect("first operation");
    let second_cancellation = CancellationToken::new();
    let second_operation = fixture
        .repository
        .operation(OperationKind::Repository, &second_cancellation)
        .await
        .expect("second operation");
    fixture.backend.reset_pack_gets();
    fixture.backend.block_pack_get_at(fixture.base_offset);
    let first_read = snapshot.read_blob(&first_path, &first_operation);
    let second_read = snapshot.read_blob(&second_path, &second_operation);
    let (first, second) = {
        let reads = async { tokio::join!(first_read, second_read) };
        tokio::pin!(reads);
        tokio::select! {
            _ = fixture.backend.wait_for_blocked_pack_get() => {}
            _ = &mut reads => panic!("first delta read completed before the shared base was blocked"),
        }
        tokio::task::yield_now().await;
        fixture.backend.release_blocked_pack_get();
        reads.as_mut().await
    };
    assert_eq!(first.expect("first blob").bytes.as_ref(), first_expected);
    assert_eq!(second.expect("second blob").bytes.as_ref(), second_expected);
    first_operation.finish(Ok(())).await.expect("finish first");
    second_operation
        .finish(Ok(()))
        .await
        .expect("finish second");
    assert_eq!(
        fixture.backend.pack_gets(),
        3,
        "two deltas must share their one full base fetch"
    );
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn batched_delta_read_reuses_a_base_verified_by_an_earlier_operation() {
    let fixture = publish(DeltaKind::RefShared, false, RepositoryOptions::default()).await;
    fixture.runtime.disable_pack_windows();
    let [(first_path, _), (second_path, expected)] = fixture.shared_paths.clone().unwrap();
    let cancellation = CancellationToken::new();
    let setup = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .unwrap();
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &setup)
        .await
        .unwrap();
    snapshot.read_blob(&first_path, &setup).await.unwrap();
    let oid = snapshot
        .entry(&second_path, &setup)
        .await
        .unwrap()
        .unwrap()
        .oid;
    setup.finish(Ok(())).await.unwrap();

    fixture.backend.reset_pack_gets();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .unwrap();
    let objects = operation.read_objects(&[oid]).await.unwrap();
    operation.finish(Ok(())).await.unwrap();
    fixture.runtime.shutdown().await;
    assert_eq!(objects[0].data.as_ref(), expected);
    assert_eq!(
        fixture.backend.pack_gets(),
        1,
        "the verified base must not be fetched again"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn batched_objects_materialize_selected_delta_bases_from_one_range() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    fixture.runtime.disable_pack_windows();
    let cancellation = CancellationToken::new();
    let setup = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("setup operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &setup)
        .await
        .expect("snapshot");
    let mut oids = Vec::new();
    for (path, _) in &fixture.blob_paths {
        oids.push(
            snapshot
                .entry(path, &setup)
                .await
                .expect("blob entry")
                .expect("blob exists")
                .oid,
        );
    }
    setup.finish(Ok(())).await.expect("finish setup");

    fixture.backend.reset_pack_gets();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("batch operation");
    let objects = operation.read_objects(&oids).await.expect("batch objects");
    for (object, (_, expected)) in objects.iter().zip(&fixture.blob_paths) {
        assert_eq!(object.kind, gix_object::Kind::Blob);
        assert_eq!(object.data.as_ref(), expected);
    }
    operation.finish(Ok(())).await.expect("finish batch");
    assert_eq!(
        fixture.backend.pack_gets(),
        1,
        "selected delta bases must reuse their coalesced batch range"
    );
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_distinct_reads_never_exceed_origin_admission_bound() {
    let runtime_options = RuntimeOptions {
        max_origin_concurrency: 2,
        ..RuntimeOptions::default()
    };
    let fixture = publish_with_runtime(
        DeltaKind::Ref,
        false,
        RepositoryOptions::default(),
        runtime_options,
    )
    .await;
    fixture.runtime.disable_pack_windows();
    let setup_cancellation = CancellationToken::new();
    let setup = fixture
        .repository
        .operation(OperationKind::Repository, &setup_cancellation)
        .await
        .expect("setup operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &setup)
        .await
        .expect("snapshot");
    snapshot
        .entry(&fixture.blob_paths[0].0, &setup)
        .await
        .expect("warm root tree");
    setup.finish(Ok(())).await.expect("finish setup");

    let mut operations = Vec::new();
    for _ in 0..16 {
        operations.push(
            fixture
                .repository
                .operation(OperationKind::Repository, &CancellationToken::new())
                .await
                .expect("operation"),
        );
    }
    fixture.backend.slow_pack_gets();
    let reads =
        operations
            .into_iter()
            .zip(&fixture.blob_paths)
            .map(|(operation, (path, expected))| {
                let snapshot = snapshot.clone();
                let path = path.clone();
                let expected = expected.clone();
                async move {
                    let result = snapshot.read_blob(&path, &operation).await;
                    assert_eq!(result.as_ref().expect("blob").bytes.as_ref(), expected);
                    operation.finish(result.map(|_| ())).await
                }
            });
    for result in futures_util::future::join_all(reads).await {
        result.expect("finish read");
    }
    assert_eq!(fixture.backend.max_active_pack_gets(), 2);
    let occupancy = fixture.runtime.snapshot().await;
    assert_eq!(occupancy.active_object_flights, 0);
    assert_eq!(occupancy.active_pack_index_flights, 0);
    assert!(occupancy.object_entries <= runtime_options.max_object_cache_entries);
    assert!(occupancy.object_bytes <= runtime_options.max_object_cache_bytes);
    assert!(occupancy.parsed_entries <= runtime_options.max_parsed_cache_entries);
    assert!(occupancy.parsed_bytes <= runtime_options.max_parsed_cache_bytes);
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_last_cold_waiter_drains_shared_origin_work() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &operation)
        .await
        .expect("snapshot");
    fixture.backend.block_next_pack_get();
    let path = fixture.target_path.clone();
    let read = tokio::spawn(async move {
        let result = snapshot.read_blob(&path, &operation).await;
        operation.finish(result).await
    });
    fixture.backend.wait_for_blocked_pack_get().await;
    cancellation.cancel();
    let result = tokio::time::timeout(Duration::from_secs(2), read)
        .await
        .expect("last caller drains pending origin")
        .expect("reader joins");
    let active = fixture.backend.active_pack_gets.load(Ordering::SeqCst);
    let flights = fixture.runtime.snapshot().await.active_object_flights;
    fixture.runtime.shutdown().await;
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!((active, flights), (0, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_one_cold_waiter_does_not_cancel_shared_origin_work() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let setup_cancellation = CancellationToken::new();
    let setup_operation = fixture
        .repository
        .operation(OperationKind::Repository, &setup_cancellation)
        .await
        .expect("setup operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &setup_operation)
        .await
        .expect("snapshot");
    setup_operation.finish(Ok(())).await.expect("finish setup");

    fixture.backend.block_next_pack_get();
    let cancelled = CancellationToken::new();
    let cancelled_operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancelled)
        .await
        .expect("cancelled operation");
    let cancelled_snapshot = snapshot.clone();
    let cancelled_path = fixture.target_path.clone();
    let cancelled_task = tokio::spawn(async move {
        let result = cancelled_snapshot
            .read_blob(&cancelled_path, &cancelled_operation)
            .await;
        cancelled_operation.finish(result).await
    });
    fixture.backend.wait_for_blocked_pack_get().await;

    let survivor = CancellationToken::new();
    let survivor_operation = fixture
        .repository
        .operation(OperationKind::Repository, &survivor)
        .await
        .expect("survivor operation");
    let survivor_snapshot = snapshot.clone();
    let survivor_path = fixture.target_path.clone();
    let survivor_task = tokio::spawn(async move {
        let result = survivor_snapshot
            .read_blob(&survivor_path, &survivor_operation)
            .await;
        survivor_operation.finish(result).await
    });
    tokio::task::yield_now().await;
    cancelled.cancel();
    let cancelled_result = tokio::time::timeout(Duration::from_secs(1), cancelled_task)
        .await
        .expect("cancelled waiter returns promptly")
        .expect("cancelled task joins");
    assert!(matches!(cancelled_result, Err(Error::Cancelled)));

    fixture.backend.release_blocked_pack_get();
    let survivor_blob = tokio::time::timeout(Duration::from_secs(5), survivor_task)
        .await
        .expect("surviving waiter completes")
        .expect("surviving task joins")
        .expect("surviving read succeeds");
    assert_eq!(survivor_blob.bytes.as_ref(), fixture.expected);
    assert_runtime_is_within_configured_bounds(&fixture.runtime, RuntimeOptions::default()).await;
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_ofs_delta_using_verified_pack_index() {
    let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
    let bytes = read_target(&fixture).await.expect("read OFS delta");
    assert_eq!(bytes.as_ref(), fixture.expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_packed_entry_with_wrong_crc() {
    let fixture = publish(DeltaKind::Ref, true, RepositoryOptions::default()).await;
    let error = read_target(&fixture)
        .await
        .expect_err("CRC mismatch must fail");
    assert!(
        contains_crc_mismatch(&error, fixture.target),
        "expected CRC mismatch for {}, got {error:?}",
        fixture.target
    );
    assert_runtime_is_within_configured_bounds(&fixture.runtime, RuntimeOptions::default()).await;
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancellation_prevents_operation_start() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let error = match fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
    {
        Ok(_) => panic!("cancelled operation must fail"),
        Err(error) => error,
    };
    assert!(matches!(error, Error::Cancelled));
}

#[tokio::test(flavor = "multi_thread")]
async fn operation_deadline_cancels_work_and_reports_timeout() {
    let operation_limits = OperationLimits {
        max_duration: Duration::from_secs(1),
        ..OperationLimits::default()
    };
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation_with_limits(OperationKind::Repository, &cancellation, operation_limits)
        .await
        .expect("operation opens before deadline");
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let result = async {
        fixture
            .repository
            .snapshot(
                &Revision::Reference("refs/heads/main".to_owned()),
                &operation,
            )
            .await?;
        Ok(())
    }
    .await;
    let error = operation
        .finish(result)
        .await
        .expect_err("expired operation must fail");
    assert!(matches!(
        error,
        Error::Timeout {
            operation: "repository operation"
        }
    ));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pinned_snapshot_warm_reads_obey_independent_operation_limits() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Snapshot, &cancellation)
        .await
        .unwrap();
    let result = fixture
        .repository
        .snapshot(
            &Revision::Reference("refs/heads/main".to_owned()),
            &operation,
        )
        .await;
    let snapshot = operation.finish(result).await.unwrap();
    read_target(&fixture).await.unwrap();

    let limits = OperationLimits {
        max_response_bytes: 1,
        ..OperationLimits::default()
    };
    let operation = fixture
        .repository
        .operation_with_limits(OperationKind::Content, &cancellation, limits)
        .await
        .unwrap();
    let result = snapshot.read_blob(&fixture.target_path, &operation).await;
    let result = operation.finish(result).await;
    fixture.runtime.shutdown().await;
    assert!(contains_limit_exceeded(
        &result.unwrap_err(),
        "response bytes"
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_operation_cancels_deadline_and_shutdown_drains_cleanup() {
    let operation_limits = OperationLimits {
        max_duration: Duration::from_secs(60),
        ..OperationLimits::default()
    };
    let options = RepositoryOptions::new(ObjectLimits::default(), operation_limits)
        .expect("repository options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");

    drop(operation);

    tokio::time::timeout(Duration::from_secs(2), fixture.runtime.shutdown())
        .await
        .expect("shutdown drains dropped operation cleanup before its deadline");
}

#[tokio::test(flavor = "multi_thread")]
async fn runtime_shutdown_cancels_and_waits_for_active_operation_cleanup() {
    let operation_limits = OperationLimits {
        max_duration: Duration::from_secs(60),
        ..OperationLimits::default()
    };
    let options = RepositoryOptions::new(ObjectLimits::default(), operation_limits)
        .expect("repository options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let operation_cancellation = operation.cancellation().clone();
    let runtime = Arc::clone(&fixture.runtime);
    let mut shutdown = tokio::spawn(async move {
        runtime.shutdown().await;
    });

    tokio::time::timeout(Duration::from_secs(1), operation_cancellation.cancelled())
        .await
        .expect("runtime shutdown cancels active operations");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut shutdown)
            .await
            .is_err(),
        "runtime reported drained while an operation still owned its locator"
    );

    drop(operation);

    tokio::time::timeout(Duration::from_secs(2), shutdown)
        .await
        .expect("shutdown drains operation cleanup")
        .expect("shutdown task joins");
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_entry_before_fetch_when_packed_budget_is_too_small() {
    let object = ObjectLimits {
        max_packed_entry_bytes: 1,
        ..ObjectLimits::default()
    };
    let options = RepositoryOptions::new(object, Default::default()).expect("options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let error = read_target(&fixture)
        .await
        .expect_err("packed entry budget must fail");
    assert!(matches!(
        error,
        Error::LimitExceeded {
            limit: "packed entry bytes",
            ..
        }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn nested_path_stops_at_the_traversal_depth_budget() {
    let operation = OperationLimits {
        max_depth: 2,
        ..OperationLimits::default()
    };
    let options = RepositoryOptions::new(ObjectLimits::default(), operation).expect("options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Entry, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(
                &Revision::Reference("refs/heads/main".to_owned()),
                &operation,
            )
            .await?;
        let path = GitPath::new(Bytes::from_static(b"dir/nested/deep.txt"))?;
        snapshot.entry(&path, &operation).await
    }
    .await;
    let error = operation
        .finish(result)
        .await
        .expect_err("the third component must exceed the depth budget");
    assert!(matches!(
        error,
        Error::LimitExceeded {
            limit: "traversal depth",
            actual: 3,
            maximum: 2,
        }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn aggregate_fetch_budget_rejects_before_origin_range_read() {
    let limits = OperationLimits {
        max_fetched_bytes: 1,
        ..OperationLimits::default()
    };
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    fixture.backend.reset_pack_gets();
    let result = async {
        let operation = fixture
            .repository
            .operation_with_limits(OperationKind::Repository, &CancellationToken::new(), limits)
            .await?;
        read_target_in_operation(&fixture, operation).await
    }
    .await;
    let error = result.expect_err("aggregate fetched bytes must fail");
    assert!(contains_limit_exceeded(&error, "fetched bytes"));
    assert_eq!(fixture.backend.pack_gets(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn aggregate_inflated_budget_rejects_before_decode_and_cache_insert() {
    let operation = OperationLimits {
        max_inflated_bytes: 1,
        ..OperationLimits::default()
    };
    let options = RepositoryOptions::new(ObjectLimits::default(), operation).expect("options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    fixture.runtime.disable_pack_windows();
    let first = read_target(&fixture)
        .await
        .expect_err("aggregate inflated bytes must fail");
    assert!(
        contains_limit_exceeded(&first, "inflated bytes"),
        "unexpected first error: {first:?}"
    );

    // Encoded read-ahead may remain hot; failed inflation must not publish
    // a verified object into the decoded cache.
    assert_eq!(fixture.runtime.snapshot().await.object_entries, 0);
    let second = read_target(&fixture)
        .await
        .expect_err("failed decode must not become a cache hit");
    assert!(
        contains_limit_exceeded(&second, "inflated bytes"),
        "unexpected second error: {second:?}"
    );
    assert_eq!(fixture.runtime.snapshot().await.object_entries, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_object_cache_cannot_bypass_the_logical_work_budget() {
    let operation_limits = OperationLimits {
        max_logical_objects: 10,
        ..OperationLimits::default()
    };
    let options = RepositoryOptions::new(ObjectLimits::default(), operation_limits)
        .expect("repository options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    read_target(&fixture).await.expect("prime verified caches");
    fixture.backend.reset_pack_gets();

    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result: crab_remote_git::Result<()> = async {
        let snapshot = fixture
            .repository
            .snapshot(
                &Revision::Reference("refs/heads/main".to_owned()),
                &operation,
            )
            .await?;
        loop {
            snapshot.read_blob(&fixture.target_path, &operation).await?;
        }
    }
    .await;
    let error = operation
        .finish(result)
        .await
        .expect_err("logical work must remain bounded on cache hits");
    assert!(matches!(
        error,
        Error::LimitExceeded {
            limit: "logical objects",
            ..
        }
    ));
    assert_eq!(fixture.backend.pack_gets(), 0);
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn blob_response_budget_is_enforced_after_verified_read() {
    let operation = OperationLimits {
        max_response_bytes: 1,
        ..OperationLimits::default()
    };
    let options = RepositoryOptions::new(ObjectLimits::default(), operation).expect("options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let error = read_target(&fixture)
        .await
        .expect_err("response bytes must fail");
    assert!(matches!(
        error,
        Error::LimitExceeded {
            limit: "response bytes",
            ..
        }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_oversized_blob_before_allocating_its_result() {
    let object = ObjectLimits {
        max_object_bytes: 50 * 1_024,
        ..ObjectLimits::default()
    };
    let options = RepositoryOptions::new(object, Default::default()).expect("options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let error = read_target(&fixture)
        .await
        .expect_err("oversized decoded blob must fail");
    assert!(
        contains_limit_exceeded(&error, "decoded object bytes"),
        "unexpected oversized decoded blob error: {error:?}"
    );

    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("metadata operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let metadata = snapshot
            .blob_metadata(&fixture.target_path, &operation)
            .await?;
        assert_eq!(metadata.git_size, fixture.expected.len() as u64);
        assert_eq!(metadata.classification, ContentClassification::OrdinaryGit);
        assert_eq!(metadata.logical_size, Some(fixture.expected.len() as u64));
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish metadata");
}

#[tokio::test(flavor = "multi_thread")]
async fn history_pages_are_deterministic_and_bound_to_start_and_mode() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let first = snapshot
            .history(
                HistoryTraversal::AllParents,
                &PageRequest::new(1, None)?,
                &operation,
            )
            .await?;
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0].oid, snapshot.commit_oid());
        let cursor = first.next.expect("history continuation");
        let second = snapshot
            .history(
                HistoryTraversal::AllParents,
                &PageRequest::new(1, Some(cursor.clone()))?,
                &operation,
            )
            .await?;
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].oid, fixture.root_commit);
        assert!(second.next.is_some());
        assert!(matches!(
            snapshot
                .history(
                    HistoryTraversal::FirstParent,
                    &PageRequest::new(1, Some(cursor))?,
                    &operation,
                )
                .await,
            Err(Error::InvalidCursor {
                reason: CursorError::ContextMismatch
            })
        ));
        let first_parent = snapshot
            .history(
                HistoryTraversal::FirstParent,
                &PageRequest::new(10, None)?,
                &operation,
            )
            .await?;
        assert_eq!(first_parent.items.len(), 2);
        assert!(first_parent.next.is_none());
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn resumed_first_parent_pages_do_not_read_the_skipped_prefix() {
    for indexed in [false, true] {
        let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
        let graph = if indexed {
            Some(publish_complete_graph(&fixture, true).await)
        } else {
            None
        };
        let cancel = CancellationToken::new();
        let setup = fixture
            .repository
            .operation(OperationKind::History, &cancel)
            .await
            .unwrap();
        let result = async {
            let snapshot = fixture
                .repository
                .snapshot(&Revision::Reference("main".into()), &setup)
                .await?;
            snapshot
                .history(
                    HistoryTraversal::FirstParent,
                    &PageRequest::new(1, None)?,
                    &setup,
                )
                .await
        }
        .await;
        let cursor = setup.finish(result).await.unwrap().next.unwrap();

        // The continuation is exercised with a fresh runtime, not a warm
        // parsed-commit cache that could hide a prefix walk's physical reads.
        let (repository, runtime) = reopen_fixture(&fixture).await;
        let repository = if let Some(hash) = graph {
            repository.with_commit_graph(&hash, &cancel).await.unwrap()
        } else {
            repository
        };
        let operation = repository
            .operation_with_limits(
                OperationKind::History,
                &cancel,
                OperationLimits {
                    max_history_commits: 1,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let result = async {
            let snapshot = repository
                .snapshot(&Revision::Reference("main".into()), &operation)
                .await?;
            snapshot
                .history(
                    HistoryTraversal::FirstParent,
                    &PageRequest::new(17, Some(cursor))?,
                    &operation,
                )
                .await
        }
        .await;
        let page = operation.finish(result).await.unwrap();
        assert_eq!(
            (
                page.items
                    .iter()
                    .map(|commit| commit.oid)
                    .collect::<Vec<_>>(),
                page.next
            ),
            (vec![fixture.root_commit], None)
        );
        runtime.shutdown().await;
        fixture.runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_history_reuses_verified_parents_and_preserves_semantic_limits() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let graph = publish_complete_graph(&fixture, true).await;
    let cancel = CancellationToken::new();
    let repository = fixture
        .repository
        .clone()
        .with_commit_graph(&graph, &cancel)
        .await
        .unwrap();
    let operation = repository
        .operation(OperationKind::History, &cancel)
        .await
        .unwrap();
    let snapshot = repository
        .snapshot(&Revision::Reference("main".into()), &operation)
        .await
        .unwrap();
    let request = PageRequest::new(10, None).unwrap();
    let result = snapshot
        .history(HistoryTraversal::FirstParent, &request, &operation)
        .await;
    let expected = operation.finish(result).await.unwrap();
    for (limits, failure) in [
        (
            OperationLimits {
                max_entries: 1,
                ..Default::default()
            },
            None,
        ),
        (
            OperationLimits {
                max_logical_objects: 1,
                ..Default::default()
            },
            Some("logical objects"),
        ),
        (
            OperationLimits {
                max_history_commits: 1,
                ..Default::default()
            },
            Some("history commits"),
        ),
        (
            OperationLimits {
                max_response_bytes: 1,
                ..Default::default()
            },
            Some("response bytes"),
        ),
    ] {
        let operation = repository
            .operation_with_limits(OperationKind::History, &cancel, limits)
            .await
            .unwrap();
        let result = snapshot
            .history(HistoryTraversal::FirstParent, &request, &operation)
            .await;
        match (operation.finish(result).await, failure) {
            (Ok(page), None) => assert_eq!(page, expected),
            (Err(error), Some(limit)) => {
                assert!(contains_limit_exceeded(&error, limit), "{error:?}")
            }
            (result, failure) => {
                panic!("unexpected history result: {result:?}, expected {failure:?}")
            }
        }
    }
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commit_time_history_continuations_keep_their_order() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancel = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::History, &cancel)
        .await
        .unwrap();
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".into()), &operation)
            .await?;
        let first = snapshot
            .history_by_commit_time(&PageRequest::new(1, None)?, &operation)
            .await?;
        assert_eq!(first.items[0].oid, snapshot.commit_oid());
        let cursor = first.next.expect("commit-time continuation");
        let cursor = PageCursor::from_bytes(Bytes::copy_from_slice(cursor.as_bytes()))?;
        let next = snapshot
            .history_by_commit_time(&PageRequest::new(1, Some(cursor.clone()))?, &operation)
            .await?;
        assert_eq!(next.items[0].oid, fixture.root_commit);
        assert!(matches!(
            snapshot
                .history(
                    HistoryTraversal::AllParents,
                    &PageRequest::new(1, Some(cursor))?,
                    &operation
                )
                .await,
            Err(Error::InvalidCursor {
                reason: CursorError::ContextMismatch
            })
        ));
        Ok(())
    }
    .await;
    operation.finish(result).await.unwrap();
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn history_seek_cursors_preserve_context_and_tagged_offset_cursors() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancel = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::History, &cancel)
        .await
        .unwrap();
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".into()), &operation)
            .await?;
        let first = snapshot
            .history(
                HistoryTraversal::FirstParent,
                &PageRequest::new(1, None)?,
                &operation,
            )
            .await?;
        let cursor = first.next.unwrap();
        assert_eq!(
            PageCursor::from_bytes(Bytes::copy_from_slice(cursor.as_bytes()))?,
            cursor
        );
        let root = fixture
            .repository
            .snapshot(&Revision::Commit(fixture.root_commit), &operation)
            .await?;
        for (snapshot, mode) in [
            (&root, HistoryTraversal::FirstParent),
            (&snapshot, HistoryTraversal::AllParents),
        ] {
            assert!(matches!(
                snapshot
                    .history(
                        mode,
                        &PageRequest::new(2, Some(cursor.clone()))?,
                        &operation
                    )
                    .await,
                Err(Error::InvalidCursor {
                    reason: CursorError::ContextMismatch
                })
            ));
        }
        let mut malformed = cursor.as_bytes().to_vec();
        malformed[22] = HistoryTraversal::AllParents as u8;
        assert!(PageCursor::from_bytes(malformed).is_err());
        assert!(PageCursor::from_bytes(Bytes::copy_from_slice(&cursor.as_bytes()[..42])).is_err());

        // These exact alpha.1 bytes mean offset 1, never a resume OID.
        let mut released = vec![1, 2];
        released.extend_from_slice(snapshot.commit_oid().as_bytes());
        released.push(HistoryTraversal::FirstParent as u8);
        released.extend_from_slice(&1u64.to_be_bytes());
        let released = PageCursor::from_bytes(released)?;
        let second = snapshot
            .history(
                HistoryTraversal::FirstParent,
                &PageRequest::new(7, Some(released.clone()))?,
                &operation,
            )
            .await?;
        assert_eq!(
            (
                second
                    .items
                    .iter()
                    .map(|commit| commit.oid)
                    .collect::<Vec<_>>(),
                second.next
            ),
            (vec![fixture.root_commit], None)
        );
        Ok((snapshot, released))
    }
    .await;
    let (snapshot, released) = operation.finish(result).await.unwrap();
    let strict = fixture
        .repository
        .operation_with_limits(
            OperationKind::History,
            &cancel,
            OperationLimits {
                max_history_commits: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let result = snapshot
        .history(
            HistoryTraversal::FirstParent,
            &PageRequest::new(1, Some(released)).unwrap(),
            &strict,
        )
        .await;
    let error = strict.finish(result).await.unwrap_err();
    assert!(contains_limit_exceeded(&error, "history commits"));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ahead_history_excludes_every_base_ancestor_and_binds_both_commits() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::History, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let head = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let head_oid = head.commit_oid();
        let base = fixture
            .repository
            .snapshot(&Revision::Commit(fixture.root_commit), &operation)
            .await?;
        let first = head
            .ahead_history(&base, &PageRequest::new(1, None)?, &operation)
            .await?;
        assert_eq!(
            first
                .items
                .iter()
                .map(|commit| commit.oid)
                .collect::<Vec<_>>(),
            vec![head_oid]
        );
        let cursor = first.next.expect("ahead-history continuation");
        let second = head
            .ahead_history(
                &base,
                &PageRequest::new(1, Some(cursor.clone()))?,
                &operation,
            )
            .await?;
        assert_eq!(
            second
                .items
                .iter()
                .map(|commit| commit.oid)
                .collect::<Vec<_>>(),
            vec![fixture.side_commit]
        );
        assert!(second.next.is_none());

        let other_base = fixture
            .repository
            .snapshot(&Revision::Commit(fixture.semantic_base_commit), &operation)
            .await?;
        assert!(matches!(
            head.ahead_history(&other_base, &PageRequest::new(1, Some(cursor))?, &operation,)
                .await,
            Err(Error::InvalidCursor {
                reason: CursorError::ContextMismatch
            })
        ));
        let equal = head
            .ahead_history(&head, &PageRequest::new(10, None)?, &operation)
            .await?;
        assert!(equal.items.is_empty());
        assert!(equal.next.is_none());
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ahead_history_pages_keep_first_parent_order_when_the_index_changes() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let graph = publish_complete_graph(&fixture, true).await;
    let cancellation = CancellationToken::new();
    let indexed = fixture
        .repository
        .with_commit_graph(&graph, &cancellation)
        .await
        .unwrap();
    let page = async |repository: &crab_remote_git::RemoteGitRepository,
                      limit: usize,
                      after: Option<PageCursor>| {
        let operation = repository
            .operation(OperationKind::History, &cancellation)
            .await?;
        let result = async {
            let head = repository
                .snapshot(&Revision::Reference("main".into()), &operation)
                .await?;
            let base = repository
                .snapshot(&Revision::Commit(fixture.semantic_base_commit), &operation)
                .await?;
            head.ahead_history(&base, &PageRequest::new(limit, after)?, &operation)
                .await
        }
        .await;
        operation.finish(result).await
    };
    for (first_capture, second_capture) in [
        (&fixture.repository, &indexed),
        (&indexed, &fixture.repository),
    ] {
        let first = page(first_capture, 2, None).await.unwrap();
        assert_eq!(first.items.len(), 2);
        assert_eq!(first.items[1].oid, fixture.root_commit);
        let cursor = first.next.unwrap();
        assert_eq!(&cursor.as_bytes()[..2], &[2, 4]);
        let resumed = page(second_capture, 1, Some(cursor)).await.unwrap();
        assert_eq!(resumed.items.len(), 1);
        assert_eq!(resumed.items[0].oid, fixture.side_commit);
        assert!(resumed.next.is_none());
    }

    // The tagged cursor had no order field. Its indexed offset still counts
    // the higher-generation side parent before the first parent.
    let first = page(&indexed, 1, None).await.unwrap();
    let mut released = vec![1, 4];
    released.extend_from_slice(first.items[0].oid.as_bytes());
    released.extend_from_slice(fixture.semantic_base_commit.as_bytes());
    released.extend_from_slice(&1u64.to_be_bytes());
    let released = PageCursor::from_bytes(released).unwrap();
    let second = page(&indexed, 1, Some(released)).await.unwrap();
    assert_eq!(second.items[0].oid, fixture.side_commit);
    let cursor = second.next.unwrap();
    assert_eq!(&cursor.as_bytes()[..2], &[1, 4]);
    let last = page(&indexed, 1, Some(cursor)).await.unwrap();
    assert_eq!(last.items[0].oid, fixture.root_commit);
    assert!(last.next.is_none());
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn indexed_ahead_history_spends_history_budget_on_topic_commits() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let graph = publish_complete_graph(&fixture, true).await;
    let cancellation = CancellationToken::new();
    let repository = fixture
        .repository
        .with_commit_graph(&graph, &cancellation)
        .await
        .unwrap();
    let operation = repository
        .operation_with_limits(
            OperationKind::History,
            &cancellation,
            OperationLimits {
                max_history_commits: 1,
                ..OperationLimits::default()
            },
        )
        .await
        .unwrap();
    let result = async {
        let head = repository
            .snapshot(&Revision::Reference("main".into()), &operation)
            .await?;
        let base = repository
            .snapshot(&Revision::Commit(fixture.side_commit), &operation)
            .await?;
        let page = head
            .ahead_history(&base, &PageRequest::new(1, None)?, &operation)
            .await?;
        assert_eq!(
            page.items.iter().map(|item| item.oid).collect::<Vec<_>>(),
            [head.commit_oid()]
        );
        assert!(page.next.is_none());
        Ok(())
    }
    .await;
    let result = operation.finish(result).await;
    fixture.runtime.shutdown().await;
    result.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn path_history_uses_raw_commits_and_omits_unchanged_merges() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let history = snapshot
            .path_history(
                &fixture.target_path,
                HistoryTraversal::AllParents,
                &PageRequest::new(10, None)?,
                &operation,
            )
            .await?;
        assert_eq!(history.items.len(), 1);
        assert_eq!(history.items[0].commit.oid, fixture.root_commit);
        assert_eq!(history.items[0].kind, crab_remote_git::ChangeKind::Added);
        assert!(history.next.is_none());
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn semantic_changes_cover_modes_types_rename_like_paths_binary_and_pointers() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let base = fixture
            .repository
            .snapshot(&Revision::Reference("semantic-base".to_owned()), &operation)
            .await?;
        let head = fixture
            .repository
            .snapshot(&Revision::Reference("semantic-head".to_owned()), &operation)
            .await?;
        assert_eq!(base.commit_oid(), fixture.semantic_base_commit);
        assert_eq!(head.commit_oid(), fixture.semantic_head_commit);

        let comparison = head.compare(&base, &operation).await?;
        for (path, expected) in [
            (b"binary.dat".as_slice(), ChangeKind::Modified),
            (b"mode.txt".as_slice(), ChangeKind::ModeChanged),
            (b"new-name.txt".as_slice(), ChangeKind::Added),
            (b"old-name.txt".as_slice(), ChangeKind::Deleted),
            (b"pointer.crab".as_slice(), ChangeKind::Modified),
            (b"text.txt".as_slice(), ChangeKind::Modified),
            (b"type".as_slice(), ChangeKind::TypeChanged),
        ] {
            assert_eq!(
                comparison
                    .changes
                    .iter()
                    .find(|change| change.path.as_bytes() == path)
                    .map(|change| change.kind),
                Some(expected),
                "unexpected comparison result for {}",
                String::from_utf8_lossy(path)
            );
        }
        assert!(
            comparison
                .changes
                .iter()
                .all(|change| !change.path.as_bytes().starts_with(b"same/"))
        );

        for (path, expected) in [
            (b"mode.txt".as_slice(), ChangeKind::ModeChanged),
            (b"type".as_slice(), ChangeKind::TypeChanged),
            (b"old-name.txt".as_slice(), ChangeKind::Deleted),
            (b"new-name.txt".as_slice(), ChangeKind::Added),
        ] {
            let path = GitPath::new(Bytes::copy_from_slice(path))?;
            let history = head
                .path_history(
                    &path,
                    HistoryTraversal::FirstParent,
                    &PageRequest::new(10, None)?,
                    &operation,
                )
                .await?;
            assert_eq!(
                history.items.first().map(|entry| entry.kind),
                Some(expected)
            );
        }

        let mode_path = GitPath::new(Bytes::from_static(b"mode.txt"))?;
        let first = head
            .path_history(
                &mode_path,
                HistoryTraversal::FirstParent,
                &PageRequest::new(1, None)?,
                &operation,
            )
            .await?;
        assert_eq!(first.items[0].commit.oid, fixture.semantic_head_commit);
        assert_eq!(first.items[0].kind, ChangeKind::ModeChanged);
        let second = head
            .path_history(
                &mode_path,
                HistoryTraversal::FirstParent,
                &PageRequest::new(1, first.next)?,
                &operation,
            )
            .await?;
        assert_eq!(second.items[0].commit.oid, fixture.semantic_base_commit);
        assert_eq!(second.items[0].kind, ChangeKind::Added);
        assert!(second.next.is_none());

        let directory = head
            .list_directory(&GitPath::root(), &PageRequest::new(100, None)?, &operation)
            .await?;
        let error = head
            .latest_directory_entry_commits(&GitPath::root(), &directory.items, &operation)
            .await
            .expect_err("attribution requires its generation-bound index");
        assert!(matches!(error, Error::PathStateIndexing { .. }));

        let binary = head
            .diff(
                &base,
                &GitPath::new(Bytes::from_static(b"binary.dat"))?,
                &operation,
            )
            .await?;
        assert_eq!(binary.classification, DiffClassification::Binary);
        assert!(binary.hunks.is_empty());
        let pointer = head
            .diff(
                &base,
                &GitPath::new(Bytes::from_static(b"pointer.crab"))?,
                &operation,
            )
            .await?;
        assert_eq!(pointer.classification, DiffClassification::CrabPointer);
        assert!(pointer.hunks.is_empty());
        let text = head
            .diff(
                &base,
                &GitPath::new(Bytes::from_static(b"text.txt"))?,
                &operation,
            )
            .await?;
        assert_eq!(text.classification, DiffClassification::Text);
        assert_eq!(text.hunks.len(), 1);
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn commit_membership_batches_share_one_bounded_history_walk() {
    let options = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_history_commits: 2,
            ..OperationLimits::default()
        },
    )
    .unwrap();
    let fixture = publish(DeltaKind::Ref, false, options).await;
    assert!(!fixture.repository.commit_graph_available());
    let cancel = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::History, &cancel)
        .await
        .unwrap();
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("semantic-head".into()), &operation)
            .await?;
        let mut membership = snapshot.commit_membership_reader(&operation)?;
        assert_eq!(
            membership
                .contains(&[fixture.semantic_head_commit, fixture.side_commit])
                .await?,
            [true, false]
        );
        assert_eq!(
            membership.contains(&[fixture.semantic_base_commit]).await?,
            [true]
        );
        Ok(())
    }
    .await;
    operation.finish(result).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn textual_diff_reports_too_large_without_partial_hunks() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let strict_options = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_diff_input_bytes: 1,
            ..OperationLimits::default()
        },
    )
    .expect("strict options");
    let cancellation = CancellationToken::new();
    let repository = capture_fixture_repository(
        fixture.layout.clone(),
        crab_remote_git::RepositoryIdentity::new("memory", "org/repo", 1).expect("identity"),
        Arc::clone(&fixture.runtime),
        strict_options,
        &cancellation,
    )
    .await
    .expect("strict repository");
    let operation = repository
        .operation(OperationKind::Diff, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let base = repository
            .snapshot(&Revision::Reference("semantic-base".to_owned()), &operation)
            .await?;
        let head = repository
            .snapshot(&Revision::Reference("semantic-head".to_owned()), &operation)
            .await?;
        let diff = head
            .diff(
                &base,
                &GitPath::new(Bytes::from_static(b"text.txt"))?,
                &operation,
            )
            .await?;
        assert_eq!(diff.classification, DiffClassification::TooLarge);
        assert!(diff.hunks.is_empty());
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn repository_semantics_match_native_git_ground_truth() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let base_oid = fixture.semantic_base_commit.to_string();
    let head_oid = fixture.semantic_head_commit.to_string();
    let native_history = native_oid_lines(
        &fixture.source_git_dir,
        &["rev-list", "--first-parent", &head_oid],
    );
    let native_path_history = native_oid_lines(
        &fixture.source_git_dir,
        &["log", "--format=%H", &head_oid, "--", "mode.txt"],
    );
    let native_changes = native_changes(&fixture.source_git_dir, &base_oid, &head_oid);
    let native_diff = git(
        &[
            "--git-dir",
            path(&fixture.source_git_dir),
            "diff",
            "--no-ext-diff",
            "--no-color",
            "--unified=0",
            &base_oid,
            &head_oid,
            "--",
            "text.txt",
        ],
        None,
    )
    .split(|byte| *byte == b'\n')
    .filter(|line| {
        (line.starts_with(b"+") && !line.starts_with(b"+++"))
            || (line.starts_with(b"-") && !line.starts_with(b"---"))
    })
    .flat_map(|line| line.iter().copied().chain(*b"\n"))
    .collect::<Vec<_>>();
    let native_blame_output = git(
        &[
            "--git-dir",
            path(&fixture.source_git_dir),
            "blame",
            "--line-porcelain",
            &head_oid,
            "--",
            "text.txt",
        ],
        None,
    );
    let native_blame = parse_oid(
        native_blame_output
            .split(|byte| byte.is_ascii_whitespace())
            .next()
            .expect("native blame object ID"),
    );
    let mut native_archive = native_tree_entries(&fixture.source_git_dir, &head_oid);
    // Archive metadata promises complete raw path order, whereas ls-tree uses
    // Git's directory-sensitive order. Preserve every entry while aligning them.
    native_archive.sort_unstable_by(|left, right| left.0.cmp(&right.0));

    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let base = fixture
            .repository
            .snapshot(&Revision::Reference("semantic-base".to_owned()), &operation)
            .await?;
        let head = fixture
            .repository
            .snapshot(&Revision::Reference("semantic-head".to_owned()), &operation)
            .await?;
        let history = head
            .history(
                HistoryTraversal::FirstParent,
                &PageRequest::new(10, None)?,
                &operation,
            )
            .await?;
        assert_eq!(
            history
                .items
                .iter()
                .map(|commit| commit.oid)
                .collect::<Vec<_>>(),
            native_history
        );

        let mode_path = GitPath::new(Bytes::from_static(b"mode.txt"))?;
        let path_history = head
            .path_history(
                &mode_path,
                HistoryTraversal::FirstParent,
                &PageRequest::new(10, None)?,
                &operation,
            )
            .await?;
        assert_eq!(
            path_history
                .items
                .iter()
                .map(|entry| entry.commit.oid)
                .collect::<Vec<_>>(),
            native_path_history
        );

        let comparison = head.compare(&base, &operation).await?;
        assert_eq!(
            comparison
                .changes
                .iter()
                .map(|change| (change.path.as_bytes().to_vec(), change.kind))
                .collect::<Vec<_>>(),
            native_changes.into_iter().collect::<Vec<_>>()
        );

        let diff = head
            .diff(
                &base,
                &GitPath::new(Bytes::from_static(b"text.txt"))?,
                &operation,
            )
            .await?;
        assert_eq!(diff.hunks.len(), 1);
        assert_eq!(diff.hunks[0].bytes.as_ref(), native_diff);

        let blame = head
            .blame(&GitPath::new(Bytes::from_static(b"text.txt"))?, &operation)
            .await?;
        assert_eq!(blame.ranges.len(), 1);
        assert_eq!(blame.ranges[0].commit.oid, native_blame);

        let archive = head.archive(&operation).await?;
        assert_eq!(
            archive
                .iter()
                .map(|entry| (entry.path.as_bytes().to_vec(), entry.mode.raw(), entry.oid))
                .collect::<Vec<_>>(),
            native_archive
        );
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn comparison_prunes_an_identical_root_tree() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let head = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let base = fixture
            .repository
            .snapshot(&Revision::Reference("root".to_owned()), &operation)
            .await?;
        fixture.backend.reset_pack_gets();
        let comparison = head.compare(&base, &operation).await?;
        assert_eq!(comparison.base, fixture.root_commit);
        assert_eq!(comparison.head, head.commit_oid());
        assert!(comparison.changes.is_empty());
        assert_eq!(fixture.backend.pack_gets(), 0);
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_classifies_equal_text_and_pointer_representations() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let head = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let base = fixture
            .repository
            .snapshot(&Revision::Reference("root".to_owned()), &operation)
            .await?;
        let text = head.diff(&base, &fixture.target_path, &operation).await?;
        assert_eq!(
            text.classification,
            crab_remote_git::DiffClassification::Text
        );
        assert!(text.hunks.is_empty());
        let pointer = head
            .diff(
                &base,
                &GitPath::new(Bytes::from_static(b"crab.pointer"))?,
                &operation,
            )
            .await?;
        assert_eq!(
            pointer.classification,
            crab_remote_git::DiffClassification::CrabPointer
        );
        assert!(pointer.hunks.is_empty());
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn blame_attributes_unchanged_lines_to_the_first_parent_root() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let blame = snapshot.blame(&fixture.target_path, &operation).await?;
        assert_eq!(blame.commit, snapshot.commit_oid());
        assert_eq!(blame.path, fixture.target_path);
        assert_eq!(blame.ranges.len(), 1);
        assert_eq!(blame.ranges[0].start, 1);
        assert_eq!(blame.ranges[0].lines, 2);
        assert_eq!(blame.ranges[0].commit.oid, fixture.root_commit);
        assert_eq!(blame.ranges[0].source_path, fixture.target_path);
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn blame_rejects_pointer_content_without_materializing_artifacts() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        assert!(matches!(
            snapshot
                .blame(
                    &GitPath::new(Bytes::from_static(b"crab.pointer"))?,
                    &operation,
                )
                .await,
            Err(Error::BlameUnsupported {
                reason: BlameUnsupportedReason::CrabPointer,
            })
        ));
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn blame_unchanged_blob_does_not_spend_comparison_budget() {
    let options = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_logical_objects: 7,
            max_blame_comparison_cells: 1,
            ..OperationLimits::default()
        },
    )
    .expect("options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let blame = snapshot.blame(&fixture.target_path, &operation).await?;
        assert_eq!(blame.ranges.len(), 1);
        assert_eq!(blame.ranges[0].commit.oid, fixture.root_commit);
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn immutable_blame_cache_is_bounded_and_replays_semantic_budgets() {
    let runtime_options = RuntimeOptions {
        max_blame_cache_entries: 1,
        max_blame_cache_bytes: 1024 * 1024,
        ..RuntimeOptions::default()
    };
    let fixture = publish_with_runtime(
        DeltaKind::Ref,
        false,
        RepositoryOptions::default(),
        runtime_options,
    )
    .await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &operation)
        .await
        .expect("snapshot");
    let first = snapshot
        .blame(&fixture.target_path, &operation)
        .await
        .expect("cold blame");
    operation.finish(Ok(())).await.expect("finish cold blame");
    assert_eq!(fixture.runtime.snapshot().await.blame_entries, 1);

    fixture.backend.reset_pack_gets();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let warm = snapshot
        .blame(&fixture.target_path, &operation)
        .await
        .expect("warm blame");
    operation.finish(Ok(())).await.expect("finish warm blame");
    assert_eq!(warm, first);
    assert_eq!(fixture.backend.pack_gets(), 0);

    let strict_options = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_blame_lines: 1,
            ..OperationLimits::default()
        },
    )
    .expect("strict options");
    let strict_repository = capture_fixture_repository(
        fixture.layout.clone(),
        crab_remote_git::RepositoryIdentity::new("memory", "org/repo", 1).expect("identity"),
        Arc::clone(&fixture.runtime),
        strict_options,
        &cancellation,
    )
    .await
    .expect("strict repository");
    let operation = strict_repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("strict operation");
    let strict_snapshot = strict_repository
        .snapshot(&Revision::Reference("main".to_owned()), &operation)
        .await
        .expect("strict snapshot");
    let error = strict_snapshot
        .blame(&fixture.target_path, &operation)
        .await
        .expect_err("cached blame must honor the stricter line budget");
    assert!(matches!(
        error,
        Error::LimitExceeded {
            limit: "blame lines",
            actual: 2,
            maximum: 1,
        }
    ));
    operation.finish(Ok(())).await.expect("finish strict blame");

    let other_path = fixture
        .blob_paths
        .iter()
        .map(|(path, _)| path)
        .find(|path| *path != &fixture.target_path)
        .expect("second blame path");
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("eviction operation");
    snapshot
        .blame(other_path, &operation)
        .await
        .expect("second blame");
    operation.finish(Ok(())).await.expect("finish second blame");
    let runtime = fixture.runtime.snapshot().await;
    assert_eq!(runtime.blame_entries, 1);
    assert!(runtime.blame_bytes <= runtime_options.max_blame_cache_bytes);
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_blob_comparison_does_not_bypass_a_stricter_blame_budget() {
    let runtime_options = RuntimeOptions {
        max_blame_cache_bytes: 256,
        ..RuntimeOptions::default()
    };
    let fixture = publish_with_runtime(
        DeltaKind::Ref,
        false,
        RepositoryOptions::default(),
        runtime_options,
    )
    .await;
    let cancel = CancellationToken::new();
    let path = GitPath::new(Bytes::from_static(b"text.txt")).unwrap();
    let mut first = None;
    for _ in 0..2 {
        let operation = fixture
            .repository
            .operation(OperationKind::Blame, &cancel)
            .await
            .unwrap();
        let result = async {
            let snapshot = fixture
                .repository
                .snapshot(&Revision::Commit(fixture.semantic_head_commit), &operation)
                .await?;
            snapshot.blame(&path, &operation).await
        }
        .await;
        let blame = operation.finish(result).await.unwrap();
        if let Some(first) = &first {
            assert_eq!(&blame, first);
        }
        first = Some(blame);
    }
    // The result exceeds this cache's byte limit; only its reusable line map fits.
    assert_eq!(fixture.runtime.snapshot().await.blame_entries, 1);
    let strict = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_blame_comparison_cells: 1,
            ..OperationLimits::default()
        },
    )
    .unwrap();
    let repository = capture_fixture_repository(
        fixture.layout.clone(),
        fixture.repository.identity().clone(),
        fixture.runtime.clone(),
        strict,
        &cancel,
    )
    .await
    .unwrap();
    let operation = repository
        .operation(OperationKind::Blame, &cancel)
        .await
        .unwrap();
    let result = async {
        let snapshot = repository
            .snapshot(&Revision::Commit(fixture.semantic_head_commit), &operation)
            .await?;
        snapshot.blame(&path, &operation).await
    }
    .await;
    let error = operation.finish(result).await.unwrap_err();
    assert!(matches!(
        error,
        Error::LimitExceeded {
            limit: "blame comparison cells",
            ..
        }
    ));
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_traversal_preserves_modes_links_submodules_and_raw_order() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await?;
        let archive = snapshot.archive(&operation).await?;
        assert!(archive.windows(2).all(|pair| pair[0].path < pair[1].path));
        let link = archive
            .iter()
            .find(|entry| entry.path.as_bytes() == b"link")
            .expect("symlink");
        assert_eq!(link.mode, EntryMode::Symlink);
        assert_eq!(
            link.bytes.as_deref(),
            Some(b"dir/nested/deep.txt".as_slice())
        );
        let module = archive
            .iter()
            .find(|entry| entry.path.as_bytes() == b"module")
            .expect("submodule");
        assert_eq!(module.mode, EntryMode::Submodule);
        assert!(module.bytes.is_none());
        assert!(archive.iter().any(|entry| {
            entry.path.as_bytes() == b"dir/nested/deep.txt"
                && entry.bytes.as_deref() == Some(b"deep content\n".as_slice())
        }));
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn consumer_failure_finalizes_as_failure_and_preserves_its_source() {
    #[derive(Default)]
    struct Metrics(std::sync::Mutex<Vec<crab_remote_git::MetricOutcome>>);
    impl crab_remote_git::RemoteGitMetrics for Metrics {
        fn record(&self, observation: crab_remote_git::MetricObservation) {
            if observation.kind == crab_remote_git::MetricKind::Operation {
                self.0.lock().unwrap().push(observation.outcome.unwrap());
            }
        }
    }
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let metrics = Arc::new(Metrics::default());
    let runtime =
        Arc::new(RemoteGitRuntime::new(RuntimeOptions::default(), metrics.clone()).unwrap());
    let cancellation = CancellationToken::new();
    let repository = capture_fixture_repository(
        fixture.layout.clone(),
        crab_remote_git::RepositoryIdentity::new("memory", "org/repo", 1).unwrap(),
        runtime.clone(),
        RepositoryOptions::default(),
        &cancellation,
    )
    .await
    .unwrap();
    let operation = repository
        .operation(OperationKind::Content, &cancellation)
        .await
        .unwrap();
    let result = operation
        .finish::<()>(Err(Error::Consumer {
            source: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "consumer validation",
            )),
        }))
        .await
        .unwrap_err();
    assert!(
        matches!(result, Error::Consumer { source } if source.downcast_ref::<std::io::Error>().unwrap().kind() == std::io::ErrorKind::InvalidInput)
    );
    assert_eq!(
        *metrics.0.lock().unwrap(),
        [crab_remote_git::MetricOutcome::Error]
    );
    runtime.shutdown().await;
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_reader_close_releases_session_without_fetching_remaining_entries() {
    for advance in [false, true] {
        let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
        let cancellation = CancellationToken::new();
        let operation = fixture
            .repository
            .operation(OperationKind::Archive, &cancellation)
            .await
            .unwrap();
        let snapshot = fixture
            .repository
            .snapshot(&Revision::Reference("main".to_owned()), &operation)
            .await
            .unwrap();
        let mut reader = snapshot.archive_reader(operation).unwrap();
        if advance {
            assert!(reader.next().await.unwrap().is_some());
        }
        let reads = fixture.backend.pack_gets();
        reader.close().await.unwrap();
        assert_eq!(fixture.backend.pack_gets(), reads);
        tokio::time::timeout(Duration::from_secs(2), fixture.runtime.shutdown())
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_stream_is_incremental_and_cancellation_terminates_with_cleanup() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".to_owned()), &operation)
        .await
        .expect("snapshot");
    let mut stream = snapshot.archive_stream(operation).expect("archive stream");
    assert!(
        stream
            .next()
            .await
            .transpose()
            .expect("first entry")
            .is_some()
    );

    cancellation.cancel();

    assert!(matches!(stream.next().await, Some(Err(Error::Cancelled))));
}

#[tokio::test(flavor = "multi_thread")]
async fn parses_merge_signature_nested_tags_and_root_commit() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let result = async {
        let main = Revision::Reference("main".to_owned());
        let snapshot = fixture.repository.snapshot(&main, &operation).await?;
        let commit = snapshot.commit(&operation).await?;
        assert_eq!(commit.parents.len(), 2);
        assert_eq!(commit.encoding.as_deref(), Some(b"UTF-8".as_slice()));
        assert_eq!(commit.signature_headers.len(), 1);

        let root = fixture
            .repository
            .resolve(&Revision::Commit(fixture.root_commit), &operation)
            .await?;
        assert_eq!(root.commit, fixture.root_commit);

        let tag = fixture
            .repository
            .resolve(&Revision::Reference("v2".to_owned()), &operation)
            .await?;
        assert_eq!(tag.commit, snapshot.commit_oid());
        assert_eq!(tag.tags.len(), 2);
        assert!(tag.tags[0].signature.is_some());
        Ok(())
    }
    .await;
    operation.finish(result).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_wrong_kind_and_unreachable_retained_commit() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let wrong_kind = fixture
        .repository
        .resolve(&Revision::Reference("blob".to_owned()), &operation)
        .await;
    assert!(matches!(
        wrong_kind,
        Err(Error::Revision {
            reason: crab_remote_git::RevisionError::NotCommit
        })
    ));
    let unreachable = fixture
        .repository
        .resolve(&Revision::Commit(fixture.unreachable), &operation)
        .await;
    assert!(matches!(
        unreachable,
        Err(Error::Revision {
            reason: crab_remote_git::RevisionError::NotReachable
        })
    ));
    operation.finish(Ok(())).await.expect("finish operation");
}

#[tokio::test(flavor = "multi_thread")]
async fn attached_graph_preserves_tag_visibility_and_rejects_retained_commits() {
    for paged in [false, true] {
        let options = RepositoryOptions::new(
            ObjectLimits::default(),
            OperationLimits {
                max_history_commits: 1,
                ..OperationLimits::default()
            },
        )
        .unwrap();
        let fixture = publish(DeltaKind::Ref, false, options).await;
        let hash = publish_complete_graph(&fixture, paged).await;
        let cancel = CancellationToken::new();
        let attached = fixture
            .repository
            .with_commit_graph(&hash, &cancel)
            .await
            .unwrap();
        assert_eq!(
            (
                fixture.repository.commit_graph_available(),
                attached.commit_graph_available()
            ),
            (false, true)
        );
        let operation = attached
            .operation(OperationKind::Resolve, &cancel)
            .await
            .unwrap();
        let result = async {
            for oid in [fixture.root_commit, fixture.side_commit] {
                assert_eq!(
                    attached
                        .resolve(&Revision::Commit(oid), &operation)
                        .await?
                        .commit,
                    oid
                );
            }
            assert!(matches!(
                attached
                    .resolve(&Revision::Commit(fixture.unreachable), &operation)
                    .await,
                Err(Error::Revision {
                    reason: crab_remote_git::RevisionError::NotReachable
                })
            ));
            assert!(
                attached
                    .resolve(&Revision::Reference("v2".to_owned()), &operation)
                    .await
                    .is_ok()
            );
            assert!(matches!(
                attached
                    .resolve(&Revision::Reference("blob".to_owned()), &operation)
                    .await,
                Err(Error::Revision {
                    reason: crab_remote_git::RevisionError::NotCommit
                })
            ));
            Ok(())
        }
        .await;
        let result = operation.finish(result).await;
        fixture.runtime.shutdown().await;
        result.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn declared_graph_uses_verified_commit_roots_including_nested_tags() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let hash = publish_complete_graph(&fixture, false).await;
    let (mut manifest, etag) = read_manifest(&fixture.store, &fixture.layout)
        .await
        .unwrap();
    manifest.commit_graph_hash = Some(hash);
    write_manifest_cas(&fixture.store, &fixture.layout, &manifest, &etag)
        .await
        .unwrap();
    let repository = capture_fixture_repository(
        fixture.layout.clone(),
        fixture.repository.identity().clone(),
        Arc::clone(&fixture.runtime),
        RepositoryOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    fixture.runtime.shutdown().await;
    assert!(
        repository.commit_graph_available(),
        "a tag to a blob must not disable commit acceleration"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn graph_attachment_rejects_other_ref_state_and_cancelled_work() {
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    let hash = publish_complete_graph(&fixture, false).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        fixture.repository.with_commit_graph(&hash, &cancel).await,
        Err(Error::Cancelled)
    ));
    let (mut manifest, etag) = read_manifest(&fixture.store, &fixture.layout)
        .await
        .unwrap();
    manifest.refs.remove("refs/tags/v2");
    manifest.peeled_refs.clear();
    manifest.seal_git_validation();
    write_manifest_cas(&fixture.store, &fixture.layout, &manifest, &etag)
        .await
        .unwrap();
    let repository = capture_fixture_repository(
        fixture.layout.clone(),
        fixture.repository.identity().clone(),
        Arc::clone(&fixture.runtime),
        RepositoryOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let result = repository
        .with_commit_graph(&hash, &CancellationToken::new())
        .await;
    fixture.runtime.shutdown().await;
    assert!(matches!(
        result,
        Err(Error::Corrupt {
            stage: crab_remote_git::CorruptionStage::CommitGraph
        })
    ));
}

async fn publish_complete_graph(fixture: &PublishedFixture, paged: bool) -> String {
    use crab_metadata::split_commit_graph::{
        CommitGraphInput, append_paged_commit_graph, append_split_commit_graph,
        upload_split_commit_graph,
    };
    let (manifest, _) = read_manifest(&fixture.store, &fixture.layout)
        .await
        .unwrap();
    let oids = git(
        &[
            "--git-dir",
            path(&fixture.source_git_dir),
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname) %(objecttype)",
        ],
        None,
    );
    let inputs = String::from_utf8(oids)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_suffix(" commit"))
        .map(|oid| {
            let raw = git(
                &[
                    "--git-dir",
                    path(&fixture.source_git_dir),
                    "cat-file",
                    "commit",
                    oid,
                ],
                None,
            );
            let commit = gix_object::CommitRef::from_bytes(&raw, gix_hash::Kind::Sha1)
                .unwrap()
                .into_owned()
                .unwrap();
            CommitGraphInput {
                oid: gix_hash::ObjectId::from_hex(oid.as_bytes())
                    .unwrap()
                    .as_bytes()
                    .try_into()
                    .unwrap(),
                tree_oid: commit.tree.as_bytes().try_into().unwrap(),
                commit_time: commit.committer.time.seconds,
                parents: commit
                    .parents
                    .iter()
                    .map(|parent| parent.as_bytes().try_into().unwrap())
                    .collect(),
            }
        })
        .collect::<Vec<_>>();
    let roots = inputs.iter().map(|input| input.oid).collect::<Vec<_>>();
    let append = if paged {
        append_paged_commit_graph
    } else {
        append_split_commit_graph
    };
    let graph = append(
        None,
        manifest.generation,
        manifest.pack_index_hash,
        manifest.git_validation_digest,
        &roots,
        inputs,
    )
    .unwrap()
    .unwrap();
    upload_split_commit_graph(&fixture.store, &fixture.layout, &graph)
        .await
        .unwrap();
    graph.descriptor_hash
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_ref_tip_snapshot_does_not_read_unrelated_roots() {
    let options = RepositoryOptions::new(
        ObjectLimits::default(),
        OperationLimits {
            max_logical_objects: 3,
            max_history_commits: 1,
            ..OperationLimits::default()
        },
    )
    .expect("options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Snapshot, &cancellation)
        .await
        .expect("operation");
    let result = fixture
        .repository
        .snapshot(&Revision::Commit(fixture.root_commit), &operation)
        .await;
    let result = operation.finish(result).await;
    fixture.runtime.shutdown().await;
    assert_eq!(
        result.expect("direct tip fits the budget").commit_oid(),
        fixture.root_commit
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn peeled_tip_resolution_verifies_its_tag_chain() {
    for corrupt in [false, true] {
        let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
        let target = if corrupt {
            fixture.root_commit
        } else {
            fixture
                .repository
                .refs()
                .head
                .as_ref()
                .expect("HEAD")
                .target
        };
        let (mut manifest, etag) = read_manifest(&fixture.store, &fixture.layout)
            .await
            .expect("manifest");
        manifest.refs.retain(|name, _| name == "refs/tags/v2");
        manifest
            .peeled_refs
            .insert("refs/tags/v2".into(), target.to_string());
        manifest.seal_git_validation();
        write_manifest_cas(&fixture.store, &fixture.layout, &manifest, &etag)
            .await
            .expect("publish tag-only refs");
        let cancellation = CancellationToken::new();
        let repository = capture_fixture_repository(
            fixture.layout.clone(),
            fixture.repository.identity().clone(),
            Arc::clone(&fixture.runtime),
            RepositoryOptions::default(),
            &cancellation,
        )
        .await
        .expect("repository");
        let operation = repository
            .operation(OperationKind::Resolve, &cancellation)
            .await
            .expect("operation");
        let result = repository
            .resolve(&Revision::Commit(target), &operation)
            .await;
        let result = operation.finish(result).await;
        fixture.runtime.shutdown().await;
        assert!(match result {
            Ok(resolved) => !corrupt && resolved.commit == target,
            Err(Error::Corrupt {
                stage: crab_remote_git::CorruptionStage::Tag,
            }) => corrupt,
            _ => false,
        });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_commit_resolution_checks_both_merge_parents_before_deeper_history() {
    for (first_parent, maximum) in [(true, 2), (false, 3)] {
        let options = RepositoryOptions::new(
            ObjectLimits::default(),
            OperationLimits {
                max_history_commits: maximum,
                ..OperationLimits::default()
            },
        )
        .expect("repository options");
        let fixture = publish(DeltaKind::Ref, false, options).await;
        let (mut manifest, etag) = read_manifest(&fixture.store, &fixture.layout)
            .await
            .expect("manifest");
        manifest.refs.retain(|name, _| name == "refs/heads/main");
        manifest.peeled_refs.clear();
        manifest.seal_git_validation();
        write_manifest_cas(&fixture.store, &fixture.layout, &manifest, &etag)
            .await
            .expect("publish merge as the only ref");
        let cancellation = CancellationToken::new();
        let repository = capture_fixture_repository(
            fixture.layout.clone(),
            fixture.repository.identity().clone(),
            Arc::clone(&fixture.runtime),
            options,
            &cancellation,
        )
        .await
        .expect("reopen fixture");
        let target = if first_parent {
            fixture.root_commit
        } else {
            fixture.side_commit
        };
        let operation = repository
            .operation(OperationKind::Resolve, &cancellation)
            .await
            .expect("operation");
        let result = repository
            .resolve(&Revision::Commit(target), &operation)
            .await;
        let resolved = operation.finish(result).await;
        fixture.runtime.shutdown().await;
        assert_eq!(
            resolved.expect("nearby parent fits the budget").commit,
            target
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_commit_reachability_stops_at_the_operation_budget() {
    let operation_limits = OperationLimits {
        max_history_commits: 1,
        ..OperationLimits::default()
    };
    let options = RepositoryOptions::new(ObjectLimits::default(), operation_limits)
        .expect("repository options");
    let fixture = publish(DeltaKind::Ref, false, options).await;
    let cancellation = CancellationToken::new();
    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .expect("operation");
    let error = fixture
        .repository
        .resolve(&Revision::Commit(fixture.unreachable), &operation)
        .await
        .expect_err("reachability must stop at its budget");
    assert!(matches!(
        error,
        Error::LimitExceeded {
            limit: "history commits",
            ..
        }
    ));
    operation.finish(Ok(())).await.expect("finish operation");
}

fn path(path: &Path) -> &str {
    path.to_str().expect("test path UTF-8")
}

fn git(args: &[&str], stdin: Option<&[u8]>) -> Vec<u8> {
    let mut child = Command::new("git")
        .args(args)
        .env("GIT_AUTHOR_NAME", "Crab Test")
        .env("GIT_AUTHOR_EMAIL", "test@crab.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "Crab Test")
        .env("GIT_COMMITTER_EMAIL", "test@crab.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn git");
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(input)
            .expect("write git stdin");
    }
    let output = child.wait_with_output().expect("wait for git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn hash_object(git_dir: &Path, bytes: &[u8]) -> gix_hash::ObjectId {
    parse_oid(&git(
        &["--git-dir", path(git_dir), "hash-object", "-w", "--stdin"],
        Some(bytes),
    ))
}

fn hash_typed_object(git_dir: &Path, kind: &str, bytes: &[u8]) -> gix_hash::ObjectId {
    parse_oid(&git(
        &[
            "--git-dir",
            path(git_dir),
            "hash-object",
            "-t",
            kind,
            "-w",
            "--stdin",
        ],
        Some(bytes),
    ))
}

fn make_tree(
    git_dir: &Path,
    entries: &[(u32, &str, gix_hash::ObjectId, &[u8])],
) -> gix_hash::ObjectId {
    let entries = entries
        .iter()
        .map(|(mode, kind, oid, name)| (*mode, *kind, *oid, name.to_vec()))
        .collect::<Vec<_>>();
    make_tree_owned(git_dir, &entries)
}

fn make_tree_owned(
    git_dir: &Path,
    entries: &[(u32, &str, gix_hash::ObjectId, Vec<u8>)],
) -> gix_hash::ObjectId {
    let mut input = Vec::new();
    for (mode, kind, oid, name) in entries {
        write!(&mut input, "{mode:o} {kind} {oid}\t").expect("write tree header");
        input.extend_from_slice(name);
        input.push(0);
    }
    parse_oid(&git(
        &["--git-dir", path(git_dir), "mktree", "-z"],
        Some(&input),
    ))
}

fn native_oid_lines(git_dir: &Path, args: &[&str]) -> Vec<gix_hash::ObjectId> {
    let mut command = vec!["--git-dir", path(git_dir)];
    command.extend_from_slice(args);
    git(&command, None)
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|value| !value.is_empty())
        .map(parse_oid)
        .collect()
}

fn native_changes(git_dir: &Path, base: &str, head: &str) -> BTreeMap<Vec<u8>, ChangeKind> {
    let output = git(
        &[
            "--git-dir",
            path(git_dir),
            "diff-tree",
            "--raw",
            "--no-abbrev",
            "--no-commit-id",
            "--no-renames",
            base,
            head,
        ],
        None,
    );
    let mut changes = BTreeMap::new();
    for line in output
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let tab = line
            .iter()
            .position(|byte| *byte == b'\t')
            .expect("raw diff path");
        let header = std::str::from_utf8(&line[1..tab]).expect("raw diff header");
        let mut fields = header.split_ascii_whitespace();
        let old_mode =
            u32::from_str_radix(fields.next().expect("old mode"), 8).expect("octal old mode");
        let new_mode =
            u32::from_str_radix(fields.next().expect("new mode"), 8).expect("octal new mode");
        let old_oid = fields.next().expect("old object ID");
        let new_oid = fields.next().expect("new object ID");
        let _status = fields.next().expect("diff status");
        let kind = if old_mode == 0 {
            ChangeKind::Added
        } else if new_mode == 0 {
            ChangeKind::Deleted
        } else if old_mode & 0o170000 != new_mode & 0o170000 {
            ChangeKind::TypeChanged
        } else if old_oid != new_oid {
            ChangeKind::Modified
        } else {
            assert_ne!(old_mode, new_mode, "native diff emitted no change");
            ChangeKind::ModeChanged
        };
        let path = line[tab + 1..].to_vec();
        if let Some(previous) = changes.insert(path.clone(), kind) {
            assert!(
                matches!(
                    (previous, kind),
                    (ChangeKind::Added, ChangeKind::Deleted)
                        | (ChangeKind::Deleted, ChangeKind::Added)
                ),
                "only a native blob/tree replacement may repeat one path"
            );
            changes.insert(path, ChangeKind::TypeChanged);
        }
    }
    changes
}

fn native_tree_entries(git_dir: &Path, revision: &str) -> Vec<(Vec<u8>, u32, gix_hash::ObjectId)> {
    git(
        &[
            "--git-dir",
            path(git_dir),
            "ls-tree",
            "-r",
            "-t",
            "-z",
            "--full-tree",
            revision,
        ],
        None,
    )
    .split(|byte| *byte == 0)
    .filter(|record| !record.is_empty())
    .map(|record| {
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .expect("tree entry path");
        let header = std::str::from_utf8(&record[..tab]).expect("tree entry header");
        let mut fields = header.split_ascii_whitespace();
        let mode =
            u32::from_str_radix(fields.next().expect("tree mode"), 8).expect("octal tree mode");
        let _kind = fields.next().expect("tree object kind");
        let oid = gix_hash::ObjectId::from_hex(fields.next().expect("tree object ID").as_bytes())
            .expect("tree object ID");
        (record[tab + 1..].to_vec(), mode, oid)
    })
    .collect()
}

fn parse_oid(bytes: &[u8]) -> gix_hash::ObjectId {
    gix_hash::ObjectId::from_hex(
        String::from_utf8(bytes.to_vec())
            .expect("object ID UTF-8")
            .trim()
            .as_bytes(),
    )
    .expect("parse object ID")
}

#[tokio::test(flavor = "multi_thread")]
async fn content_admission_stops_pending_origin_on_cancellation_and_deadline() {
    for deadline in [false, true] {
        let fixture = publish(DeltaKind::Ofs, false, RepositoryOptions::default()).await;
        let mut objects = fixture.backend.list(None);
        let path = loop {
            let object = objects
                .next()
                .await
                .expect("fixture contains pack")
                .unwrap();
            if object.location.as_ref().ends_with(".pack") {
                break object.location;
            }
        };
        let cancellation = CancellationToken::new();
        let limits = OperationLimits {
            max_duration: if deadline {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(30)
            },
            ..Default::default()
        };
        let operation = fixture
            .repository
            .operation_with_limits(OperationKind::Content, &cancellation, limits)
            .await
            .unwrap();
        let store = fixture
            .store
            .clone()
            .with_read_admission(operation.read_admission());
        fixture.backend.block_next_pack_get();
        let task = tokio::spawn(async move { store.get_with_etag(&path).await });
        tokio::time::timeout(
            Duration::from_secs(2),
            fixture.backend.wait_for_blocked_pack_get(),
        )
        .await
        .unwrap();
        if !deadline {
            cancellation.cancel();
        }
        let error = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(error, crab_storage::StorageError::ReadRejected { source }
            if matches!(source.downcast_ref::<crab_storage::StorageError>(), Some(crab_storage::StorageError::Cancelled)))
        );
        let error = operation
            .finish::<()>(Err(Error::Cancelled))
            .await
            .unwrap_err();
        assert!(matches!(
            (deadline, error),
            (true, Error::Timeout { .. }) | (false, Error::Cancelled)
        ));
        fixture.runtime.shutdown().await;
    }
}

#[tokio::test]
async fn storage_telemetry_counts_shared_reads_once_and_excludes_warm_hits() {
    use tracing_subscriber::prelude::*;

    #[derive(Clone, Default)]
    struct Reads(Arc<AtomicU64>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Reads {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() == "crab_remote_git::storage" {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    // Callsite interest is process-global. Concurrent tests can register these
    // callsites without this thread's subscriber, so exercise the application's
    // global-subscriber contract in a separate process with identical assertions.
    const CHILD: &str = "CRAB_TEST_STORAGE_TELEMETRY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = tokio::task::spawn_blocking(|| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "storage_telemetry_counts_shared_reads_once_and_excludes_warm_hits",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
        })
        .await
        .unwrap()
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let reads = Reads::default();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(reads.clone()))
        .unwrap();
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    fixture.runtime.disable_pack_windows();
    let cancellation = CancellationToken::new();
    let setup = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .unwrap();
    let snapshot = fixture
        .repository
        .snapshot(&Revision::Reference("main".into()), &setup)
        .await
        .unwrap();
    snapshot.entry(&fixture.base_path, &setup).await.unwrap();
    setup.finish(Ok(())).await.unwrap();

    let mut operations = Vec::new();
    for _ in 0..8 {
        operations.push(
            fixture
                .repository
                .operation(OperationKind::Repository, &cancellation)
                .await
                .unwrap(),
        );
    }
    fixture.backend.reset_pack_gets();
    reads.0.store(0, Ordering::SeqCst);
    fixture.backend.block_next_pack_get();
    let requests = operations
        .into_iter()
        .map(|operation| {
            let snapshot = snapshot.clone();
            let path = fixture.base_path.clone();
            async move {
                let result = snapshot.read_blob(&path, &operation).await;
                operation.finish(result).await
            }
        })
        .collect::<Vec<_>>();
    let pending = tokio::spawn(async move { futures_util::future::join_all(requests).await });
    fixture.backend.wait_for_blocked_pack_get().await;
    fixture.backend.release_blocked_pack_get();
    for result in pending.await.unwrap() {
        assert_eq!(result.unwrap().bytes.as_ref(), fixture.base_expected);
    }
    let observed = reads.0.load(Ordering::SeqCst);
    assert_eq!((fixture.backend.pack_gets(), observed), (1, 1));

    let operation = fixture
        .repository
        .operation(OperationKind::Repository, &cancellation)
        .await
        .unwrap();
    let result = snapshot.read_blob(&fixture.base_path, &operation).await;
    operation.finish(result).await.unwrap();
    assert_eq!(reads.0.load(Ordering::SeqCst), observed);
    fixture.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn indexed_path_history_matches_raw_git_changes_and_continuations() {
    use crab_metadata::path_state::{
        PathStateInput, PathStateMutation, append_path_state, upload_path_state,
    };
    use crab_metadata::split_commit_graph::load_split_commit_graph;
    let fixture = publish(DeltaKind::Ref, false, RepositoryOptions::default()).await;
    crab_metadata::layout_descriptor::ensure_canonical_layout(&fixture.store, &fixture.layout)
        .await
        .unwrap();
    let hash = publish_complete_graph(&fixture, true).await;
    let graph = load_split_commit_graph(
        &fixture.store,
        &fixture.layout,
        &hash,
        ObjectLimits::default().max_commit_graph_bytes,
    )
    .await
    .unwrap();
    let tree = |oid: &str| {
        let bytes = git(
            &[
                "--git-dir",
                path(&fixture.source_git_dir),
                "ls-tree",
                "-r",
                "-t",
                "-z",
                oid,
            ],
            None,
        );
        bytes
            .split(|byte| *byte == 0)
            .filter(|row| !row.is_empty())
            .map(|row| {
                let tab = row.iter().position(|byte| *byte == b'\t').unwrap();
                let fields = std::str::from_utf8(&row[..tab])
                    .unwrap()
                    .split(' ')
                    .collect::<Vec<_>>();
                (
                    row[tab + 1..].to_vec(),
                    (
                        u32::from_str_radix(fields[0], 8).unwrap(),
                        fields[2].to_owned(),
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    let inputs = (0..graph.descriptor.commit_count)
        .map(|ordinal| {
            let record = graph.record(ordinal).unwrap();
            let oid = gix_hash::ObjectId::Sha1(record.oid);
            let parent = record
                .parents
                .first()
                .map(|parent| graph.record(*parent).unwrap().oid);
            let before = parent
                .map(|parent| tree(&gix_hash::ObjectId::Sha1(parent).to_string()))
                .unwrap_or_default();
            let after = tree(&oid.to_string());
            let paths = before
                .keys()
                .chain(after.keys())
                .cloned()
                .collect::<BTreeSet<_>>();
            let mut mutations = paths
                .into_iter()
                .filter(|name| before.get(name) != after.get(name))
                .map(|name| {
                    let reset = before
                        .get(&name)
                        .zip(after.get(&name))
                        .is_some_and(|(old, new)| old.0 & 0o170000 != new.0 & 0o170000);
                    PathStateMutation {
                        present: after.contains_key(&name),
                        path: name,
                        reset,
                    }
                })
                .collect::<Vec<_>>();
            if parent.is_none() {
                mutations.push(PathStateMutation {
                    path: Vec::new(),
                    present: false,
                    reset: true,
                });
            }
            PathStateInput {
                oid: record.oid,
                first_parent: parent,
                author: Vec::new(),
                author_seconds: 0,
                message: Vec::new(),
                mutations,
            }
        })
        .collect();
    let write = append_path_state(None, &graph, inputs).unwrap();
    upload_path_state(
        &fixture.store,
        &fixture.layout,
        &write,
        crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    let mut captured =
        crab_metadata::manifest_store::read_repository_snapshot(&fixture.store, &fixture.layout)
            .await
            .unwrap();
    captured.manifest.commit_graph_hash = Some(hash);
    captured.manifest.path_state_hash = Some(write.descriptor_hash);
    let cancel = CancellationToken::new();
    let indexed_runtime = Arc::new(RemoteGitRuntime::default());
    let indexed = RemoteGitRepository::from_snapshot(
        fixture.layout.clone(),
        &captured,
        fixture.repository.identity().clone(),
        indexed_runtime.clone(),
        RepositoryOptions::default(),
        &cancel,
    )
    .await
    .unwrap();
    for (reference, name) in [
        ("semantic-head", "mode.txt"),
        ("semantic-head", "old-name.txt"),
        ("semantic-head", "new-name.txt"),
        ("semantic-head", "type/never"),
        ("semantic-head", "never-existed"),
    ] {
        let path_value = GitPath::new(name.as_bytes().to_vec()).unwrap();
        let mut results = Vec::new();
        for repo in [&fixture.repository, &indexed] {
            let operation = repo
                .operation(OperationKind::PathHistory, &cancel)
                .await
                .unwrap();
            let result = async {
                let snapshot = repo
                    .snapshot(&Revision::Reference(reference.to_owned()), &operation)
                    .await?;
                let mut cursor = None;
                let mut rows = Vec::new();
                loop {
                    let page = snapshot
                        .path_history(
                            &path_value,
                            HistoryTraversal::FirstParent,
                            &PageRequest::new(1, cursor)?,
                            &operation,
                        )
                        .await?;
                    rows.extend(
                        page.items
                            .into_iter()
                            .map(|entry| (entry.commit.oid, entry.kind)),
                    );
                    cursor = page.next;
                    if cursor.is_none() {
                        break;
                    }
                }
                Ok(rows)
            }
            .await;
            results.push(operation.finish(result).await.unwrap());
        }
        assert_eq!(results[0], results[1], "{reference}:{name}");
        let native = native_oid_lines(
            &fixture.source_git_dir,
            &[
                "log",
                "--first-parent",
                "--format=%H",
                "--no-renames",
                &fixture.semantic_head_commit.to_string(),
                "--",
                name,
            ],
        );
        assert_eq!(
            results[1].iter().map(|(oid, _)| *oid).collect::<Vec<_>>(),
            native,
            "{reference}:{name}"
        );
    }
    for name in ["mode.txt", "text.txt", "type.extra"] {
        let path_value = GitPath::new(name.as_bytes().to_vec()).unwrap();
        let mut results = Vec::new();
        for repo in [&fixture.repository, &indexed] {
            let operation = repo.operation(OperationKind::Blame, &cancel).await.unwrap();
            let result = async {
                let snapshot = repo
                    .snapshot(&Revision::Reference("semantic-head".to_owned()), &operation)
                    .await?;
                snapshot.blame(&path_value, &operation).await
            }
            .await;
            results.push(operation.finish(result).await.unwrap());
        }
        assert_eq!(results[0], results[1], "blame:{name}");
        let native = git(
            &[
                "--git-dir",
                path(&fixture.source_git_dir),
                "blame",
                "--first-parent",
                "--root",
                "--line-porcelain",
                &fixture.semantic_head_commit.to_string(),
                "--",
                name,
            ],
            None,
        );
        let expected = native
            .split(|byte| *byte == b'\n')
            .filter(|row| !row.starts_with(b"\t"))
            .filter_map(|row| {
                let fields = row
                    .split(|byte| byte.is_ascii_whitespace())
                    .collect::<Vec<_>>();
                (fields.len() >= 3
                    && fields[0].len() == 40
                    && fields[0].iter().all(u8::is_ascii_hexdigit))
                .then(|| parse_oid(fields[0]))
            })
            .collect::<Vec<_>>();
        let actual = results[1]
            .ranges
            .iter()
            .flat_map(|range| std::iter::repeat_n(range.commit.oid, range.lines as usize))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "native blame:{name}");
    }
    indexed_runtime.shutdown().await;
    fixture.runtime.shutdown().await;
}
