use super::*;
use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    Capsule, CapsuleGitPack, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind,
    CapsuleTransaction, CapsuleVisibilityDelta,
};
use crab_metadata::git_visibility::GitVisibilityEdit;
use crab_storage::{Store, StoreLayout};
use std::collections::BTreeMap;

const LIMIT: u64 = 8 * 1024 * 1024;

#[tokio::test]
async fn ordinary_fetch_opening_keeps_visibility_objects_cold() {
    use crab_metadata::capsule_protocol::{CapsulePointer, CapsuleRun, RepositoryRoot, RootRecord};
    use std::sync::atomic::{AtomicU64, Ordering};

    let read_bytes = Arc::new(AtomicU64::new(0));
    let observed = read_bytes.clone();
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_read_byte_observer(Arc::new(move |size| {
            observed.fetch_add(size, Ordering::Relaxed);
        }));
    let layout = StoreLayout::new(store, "repositories/control-intake".into());
    let initial =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    crab_metadata::capsule_protocol::create_root(&layout, initial.clone())
        .await
        .unwrap();
    let objects = (1u32..=32_000)
        .map(|index| format!("{index:040x}"))
        .collect::<Vec<_>>();
    let tip = objects.last().unwrap().clone();
    let transaction = CapsuleTransaction::new(
        initial.digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(tip.clone()),
            None,
        )],
    )
    .unwrap();
    let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/main".into(),
        GitVisibilityEdit::from_replacement_objects(None, tip.clone(), objects),
    )]))
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule).unwrap();
    layout
        .store()
        .create_strict(&layout.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let next = RootRecord::encode(
        initial
            .root()
            .advance(
                initial.digest(),
                BTreeMap::from([("refs/heads/main".into(), tip)]),
                BTreeMap::new(),
                vec![pointer],
                transaction.id().unwrap().as_str(),
            )
            .unwrap(),
    )
    .unwrap();
    layout
        .store()
        .put_overwrite(&layout.capsule_root_path(), next.bytes().clone())
        .await
        .unwrap();
    let capture = crab_read::capsule_protocol::CapsuleRepositoryCapture::from_root(
        layout.clone(),
        crab_metadata::capsule_protocol::load_root(&layout)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    let runtime = Arc::new(RemoteGitRuntime::default());
    read_bytes.store(0, Ordering::Relaxed);
    let result = open_capsule_repository_from_capture(
        &capture,
        true,
        false,
        &runtime,
        &CancellationToken::new(),
    )
    .await;
    let bytes = read_bytes.load(Ordering::Relaxed);
    runtime.shutdown().await;
    let (_, proof, _) = result.unwrap();
    assert!(
        matches!(proof, UploadPackVisibilityProof::TipBound { .. }) && bytes < 64 * 1024,
        "ordinary fetch opening read {bytes} bytes before selecting any requested transitions"
    );
}

pub(super) async fn fixture(
    rewrite: bool,
    checkpoint: bool,
) -> (StoreLayout<Store>, ObjectId, ObjectId) {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = StoreLayout::new(store, "repositories/negotiation".to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let seed = Box::pin(publish_commit(
        &layout,
        "refs/heads/main",
        None,
        false,
        "seed",
    ))
    .await;
    if checkpoint {
        crab_remote::checkpoint::publish_capsule_checkpoint(
            &layout,
            0,
            LIMIT,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    }
    let tip = Box::pin(publish_commit(
        &layout,
        "refs/heads/main",
        Some(seed),
        rewrite,
        "incremental",
    ))
    .await;
    (layout, seed, tip)
}

async fn publish_commit(
    layout: &StoreLayout<Store>,
    ref_name: &str,
    previous: Option<ObjectId>,
    rewrite: bool,
    message: &str,
) -> ObjectId {
    let tree = crab_remote::objects::object_id(gix_object::Kind::Tree, b"").unwrap();
    let parent = previous
        .filter(|_| !rewrite)
        .map_or(String::new(), |oid| format!("parent {oid}\n"));
    let commit = format!(
        "tree {tree}\n{parent}author Test <test@example.com> 1 +0000\ncommitter Test <test@example.com> 1 +0000\n\n{message}\n"
    )
    .into_bytes();
    let tip = crab_remote::objects::object_id(gix_object::Kind::Commit, &commit).unwrap();
    let mut objects = Vec::new();
    if previous.is_none() {
        objects.push((gix_object::Kind::Tree, Vec::new()));
    }
    objects.push((gix_object::Kind::Commit, commit));
    let mut pack_bytes = Vec::new();
    crab_git::pack_writer::write_pack(
        &mut pack_bytes,
        objects
            .iter()
            .map(|(kind, body)| Ok((*kind, body.len() as u64, body.as_slice()))),
        LIMIT,
        || false,
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.pack");
    std::fs::write(&source, &pack_bytes).unwrap();
    let indexed = crab_git::pack::install_pack_file_from_path(
        &directory.path().join("indexed"),
        &source,
        blake3::hash(&pack_bytes).to_hex().as_ref(),
        LIMIT,
    )
    .unwrap();
    let kinds = objects.iter().map(|(kind, _)| *kind).collect::<Vec<_>>();
    let kind_bytes = crab_git::pack_locator::encode_pack_kind_metadata(
        ObjectId::from_hex(indexed.git_sha1.as_bytes()).unwrap(),
        &kinds,
    )
    .unwrap();
    let pack = CapsuleGitPack::new(
        Bytes::from(pack_bytes),
        Bytes::from(std::fs::read(indexed.idx_path).unwrap()),
        Bytes::from(std::fs::read(indexed.rev_path).unwrap()),
        Bytes::from(kind_bytes),
        indexed.git_sha1,
        objects.len() as u64,
    )
    .unwrap();
    let root = crab_write::capsule_protocol::open_root(layout)
        .await
        .unwrap();
    let transaction = CapsuleTransaction::new(
        root.record().digest(),
        vec![CapsuleRefEdit::new(
            ref_name,
            previous.map(|oid: ObjectId| oid.to_string()),
            Some(tip.to_string()),
            None,
        )],
    )
    .unwrap();
    let visibility = match previous {
        Some(old) => GitVisibilityEdit::from_delta_objects(
            Some(old.to_string()),
            tip.to_string(),
            vec![tip.to_string()],
            if rewrite {
                vec![old.to_string()]
            } else {
                Vec::new()
            },
        ),
        None => GitVisibilityEdit::from_replacement_objects(
            None,
            tip.to_string(),
            vec![tree.to_string(), tip.to_string()],
        ),
    };
    let visibility =
        CapsuleVisibilityDelta::new(BTreeMap::from([(ref_name.to_owned(), visibility)])).unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![pack],
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    crab_write::capsule_protocol::publish(layout, root, &transaction, capsule)
        .await
        .unwrap();
    tip
}

#[tokio::test]
async fn authenticated_transition_finishes_negotiation_without_done() {
    let (layout, seed, tip) = fixture(false, true).await;
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let mut request = packet(b"command=fetch\n");
    request.extend_from_slice(b"0001");
    request.extend(packet(format!("want {tip}\n").as_bytes()));
    request.extend(packet(format!("have {seed}\n").as_bytes()));
    request.extend_from_slice(b"0000");
    let runtime = Arc::new(RemoteGitRuntime::default());
    let mut input = BufReader::new(Cursor::new(request));
    let mut output = Vec::new();
    let cancellation = CancellationToken::new();
    let result = serve(
        &mut input,
        &mut output,
        layout.store(),
        layout.repo_prefix(),
        &[],
        &FetchAdmissionPolicy::default(),
        false,
        root,
        &runtime,
        &cancellation,
    )
    .await;
    runtime.shutdown().await;
    result.unwrap();
    let mut response = BufReader::new(Cursor::new(&output[1..]));
    while read_packet(&mut response, &cancellation).await.unwrap() != Packet::Flush {}
    assert_eq!(
        read_packet(&mut response, &cancellation).await.unwrap(),
        Packet::Data(b"acknowledgments\n".to_vec())
    );
    assert_eq!(
        read_packet(&mut response, &cancellation).await.unwrap(),
        Packet::Data(b"ready\n".to_vec())
    );
    assert_eq!(
        read_packet(&mut response, &cancellation).await.unwrap(),
        Packet::Delimiter
    );
    assert_eq!(
        read_packet(&mut response, &cancellation).await.unwrap(),
        Packet::Data(b"packfile\n".to_vec())
    );
    let mut pack = Vec::new();
    loop {
        match read_packet(&mut response, &cancellation).await.unwrap() {
            Packet::Data(bytes) => {
                assert_eq!(bytes[0], 1);
                pack.extend_from_slice(&bytes[1..]);
            }
            Packet::Flush => break,
            other => panic!("unexpected pack packet: {other:?}"),
        }
    }
    assert_eq!(&pack[..12], b"PACK\0\0\0\x02\0\0\0\x01");
    assert_eq!(
        &pack[pack.len() - 20..],
        Sha1::digest(&pack[..pack.len() - 20]).as_slice()
    );
}

#[tokio::test]
async fn small_no_have_fetch_is_generated_without_the_shared_pack_cache() {
    let (layout, _, tip) = fixture(false, false).await;
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let mut request = packet(b"command=fetch\n");
    request.extend_from_slice(b"0001");
    request.extend(packet(format!("want {tip}\n").as_bytes()));
    request.extend(packet(b"filter blob:none\n"));
    request.extend(packet(b"done\n"));
    request.extend_from_slice(b"0000");
    let runtime = Arc::new(RemoteGitRuntime::default());
    let mut input = BufReader::new(Cursor::new(request));
    let mut output = Vec::new();
    let result = serve(
        &mut input,
        &mut output,
        layout.store(),
        layout.repo_prefix(),
        &[],
        &FetchAdmissionPolicy::default(),
        false,
        root,
        &runtime,
        &CancellationToken::new(),
    )
    .await;
    runtime.shutdown().await;
    result.unwrap();
    assert!(output.windows(9).any(|bytes| bytes == b"packfile\n"));
    let published = layout
        .store()
        .list_prefix(&layout.repo_path("generated-packs/"))
        .await
        .unwrap();
    assert!(
        published.is_empty(),
        "three-object fetch published {published:?}"
    );
}

#[tokio::test]
async fn wait_for_done_acknowledges_only_visible_history_and_waits_for_a_terminal_fetch() {
    let (layout, seed, tip) = fixture(false, true).await;
    let hidden = publish_commit(&layout, "refs/heads/hidden", None, false, "private").await;
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let mut request = Vec::new();
    for args in [
        vec!["wait-for-done".into(), format!("have {hidden}")],
        vec!["wait-for-done".into(), format!("have {seed}")],
        vec![
            format!("want {tip}"),
            "wait-for-done".into(),
            format!("have {seed}"),
        ],
        vec![format!("want {tip}"), "done".into()],
    ] {
        request.extend(packet(b"command=fetch\n"));
        request.extend_from_slice(b"0001");
        for arg in args {
            request.extend(packet(format!("{arg}\n").as_bytes()));
        }
        request.extend_from_slice(b"0000");
    }
    let runtime = Arc::new(RemoteGitRuntime::default());
    let mut output = Vec::new();
    let cancel = CancellationToken::new();
    let result = serve(
        &mut BufReader::new(Cursor::new(request)),
        &mut output,
        layout.store(),
        layout.repo_prefix(),
        &["refs/heads/hidden".into()],
        &FetchAdmissionPolicy::default(),
        false,
        root,
        &runtime,
        &cancel,
    )
    .await;
    runtime.shutdown().await;
    result.unwrap();
    let mut response = BufReader::new(Cursor::new(&output[1..]));
    while read_packet(&mut response, &cancel).await.unwrap() != Packet::Flush {}
    for line in [
        "NAK\n".into(),
        format!("ACK {seed}\n"),
        format!("ACK {seed}\n"),
    ] {
        for expected in [
            Packet::Data(b"acknowledgments\n".to_vec()),
            Packet::Data(line.into_bytes()),
            Packet::Flush,
            Packet::ResponseEnd,
        ] {
            assert_eq!(read_packet(&mut response, &cancel).await.unwrap(), expected);
        }
    }
    assert_eq!(
        read_packet(&mut response, &cancel).await.unwrap(),
        Packet::Data(b"packfile\n".to_vec())
    );
}

#[tokio::test]
async fn unknown_have_does_not_finish_negotiation_or_send_a_pack() {
    let (layout, _, tip) = fixture(false, true).await;
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let mut request = packet(b"command=fetch\n");
    request.extend_from_slice(b"0001");
    request.extend(packet(format!("want {tip}\n").as_bytes()));
    request.extend(packet(
        format!("have {}\n", ObjectId::from([9; 20])).as_bytes(),
    ));
    request.extend_from_slice(b"0000");
    let runtime = Arc::new(RemoteGitRuntime::default());
    let mut input = BufReader::new(Cursor::new(request));
    let mut output = Vec::new();
    let cancellation = CancellationToken::new();
    let result = serve(
        &mut input,
        &mut output,
        layout.store(),
        layout.repo_prefix(),
        &[],
        &FetchAdmissionPolicy::default(),
        false,
        root,
        &runtime,
        &cancellation,
    )
    .await;
    runtime.shutdown().await;
    result.unwrap();
    let mut response = BufReader::new(Cursor::new(&output[1..]));
    while read_packet(&mut response, &cancellation).await.unwrap() != Packet::Flush {}
    assert_eq!(
        read_packet(&mut response, &cancellation).await.unwrap(),
        Packet::Data(b"acknowledgments\n".to_vec())
    );
    assert_eq!(
        read_packet(&mut response, &cancellation).await.unwrap(),
        Packet::Data(b"NAK\n".to_vec())
    );
    assert_eq!(
        read_packet(&mut response, &cancellation).await.unwrap(),
        Packet::Flush
    );
    assert_eq!(
        read_packet(&mut response, &cancellation).await.unwrap(),
        Packet::ResponseEnd
    );
}

#[tokio::test]
async fn later_negotiation_wants_load_their_own_captured_transitions() {
    let (layout, _, main_tip) = fixture(false, false).await;
    let other_seed = Box::pin(publish_commit(
        &layout,
        "refs/heads/other",
        None,
        false,
        "other seed",
    ))
    .await;
    let other_tip = Box::pin(publish_commit(
        &layout,
        "refs/heads/other",
        Some(other_seed),
        false,
        "other update",
    ))
    .await;
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let mut request = Vec::new();
    for (want, have) in [(main_tip, ObjectId::from([9; 20])), (other_tip, other_seed)] {
        request.extend(packet(b"command=fetch\n"));
        request.extend_from_slice(b"0001");
        request.extend(packet(format!("want {want}\n").as_bytes()));
        request.extend(packet(format!("have {have}\n").as_bytes()));
        request.extend_from_slice(b"0000");
    }
    let runtime = Arc::new(RemoteGitRuntime::default());
    let mut input = BufReader::new(Cursor::new(request));
    let mut output = Vec::new();
    let cancellation = CancellationToken::new();
    let result = serve(
        &mut input,
        &mut output,
        layout.store(),
        layout.repo_prefix(),
        &[],
        &FetchAdmissionPolicy::default(),
        false,
        root,
        &runtime,
        &cancellation,
    )
    .await;
    runtime.shutdown().await;
    result.unwrap();
    let mut response = BufReader::new(Cursor::new(&output[1..]));
    while read_packet(&mut response, &cancellation).await.unwrap() != Packet::Flush {}
    for expected in [
        Packet::Data(b"acknowledgments\n".to_vec()),
        Packet::Data(b"NAK\n".to_vec()),
        Packet::Flush,
        Packet::ResponseEnd,
        Packet::Data(b"acknowledgments\n".to_vec()),
        Packet::Data(b"ready\n".to_vec()),
        Packet::Delimiter,
        Packet::Data(b"packfile\n".to_vec()),
    ] {
        assert_eq!(
            read_packet(&mut response, &cancellation).await.unwrap(),
            expected
        );
    }
    let mut pack = Vec::new();
    loop {
        match read_packet(&mut response, &cancellation).await.unwrap() {
            Packet::Data(bytes) => {
                assert_eq!(bytes[0], 1);
                pack.extend_from_slice(&bytes[1..]);
            }
            Packet::Flush => break,
            other => panic!("unexpected pack packet: {other:?}"),
        }
    }
    assert_eq!(&pack[..12], b"PACK\0\0\0\x02\0\0\0\x01");
    assert_eq!(
        &pack[pack.len() - 20..],
        Sha1::digest(&pack[..pack.len() - 20]).as_slice()
    );
}

#[tokio::test]
async fn reachable_non_tip_wants_keep_complete_admission_across_negotiation() {
    for checkpoint in [false, true] {
        for allow_any in [false, true] {
            let (layout, seed, tip) = fixture(false, checkpoint).await;
            let root = crab_write::capsule_protocol::open_root(&layout)
                .await
                .unwrap();
            let policy = FetchAdmissionPolicy {
                allow_any_sha_in_want: allow_any,
                allow_reachable_sha_in_want: !allow_any,
                ..FetchAdmissionPolicy::default()
            };
            let mut request = Vec::new();
            for (want, done) in [(tip, false), (seed, false), (seed, true)] {
                request.extend(packet(b"command=fetch\n"));
                request.extend_from_slice(b"0001");
                request.extend(packet(format!("want {want}\n").as_bytes()));
                if done {
                    request.extend(packet(b"done\n"));
                } else {
                    request.extend(packet(
                        format!("have {}\n", ObjectId::from([9; 20])).as_bytes(),
                    ));
                }
                request.extend_from_slice(b"0000");
            }
            let runtime = Arc::new(RemoteGitRuntime::default());
            let mut input = BufReader::new(Cursor::new(request));
            let mut output = Vec::new();
            let cancellation = CancellationToken::new();
            let result = serve(
                &mut input,
                &mut output,
                layout.store(),
                layout.repo_prefix(),
                &[],
                &policy,
                false,
                root,
                &runtime,
                &cancellation,
            )
            .await;
            runtime.shutdown().await;
            result.unwrap();
            let mut response = BufReader::new(Cursor::new(&output[1..]));
            while read_packet(&mut response, &cancellation).await.unwrap() != Packet::Flush {}
            for expected in [
                Packet::Data(b"acknowledgments\n".to_vec()),
                Packet::Data(b"NAK\n".to_vec()),
                Packet::Flush,
                Packet::ResponseEnd,
                Packet::Data(b"acknowledgments\n".to_vec()),
                Packet::Data(b"NAK\n".to_vec()),
                Packet::Flush,
                Packet::ResponseEnd,
                Packet::Data(b"packfile\n".to_vec()),
            ] {
                assert_eq!(
                    read_packet(&mut response, &cancellation).await.unwrap(),
                    expected
                );
            }
            let mut pack = Vec::new();
            loop {
                match read_packet(&mut response, &cancellation).await.unwrap() {
                    Packet::Data(bytes) => {
                        assert_eq!(bytes[0], 1);
                        pack.extend_from_slice(&bytes[1..]);
                    }
                    Packet::Flush => break,
                    other => panic!("unexpected pack packet: {other:?}"),
                }
            }
            assert_eq!(&pack[..12], b"PACK\0\0\0\x02\0\0\0\x02");
            assert_eq!(
                &pack[pack.len() - 20..],
                Sha1::digest(&pack[..pack.len() - 20]).as_slice()
            );
        }
    }
}

#[tokio::test]
async fn rewritten_branch_uses_the_authenticated_base_without_acknowledging_it() {
    for checkpoint in [false, true] {
        let (layout, seed, tip) = fixture(true, checkpoint).await;
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        let mut request = packet(b"command=fetch\n");
        request.extend_from_slice(b"0001");
        request.extend(packet(format!("want {tip}\n").as_bytes()));
        request.extend(packet(format!("have {seed}\n").as_bytes()));
        request.extend_from_slice(b"0000");
        let runtime = Arc::new(RemoteGitRuntime::default());
        let mut input = BufReader::new(Cursor::new(request));
        let mut output = Vec::new();
        let cancellation = CancellationToken::new();
        let result = serve(
            &mut input,
            &mut output,
            layout.store(),
            layout.repo_prefix(),
            &[],
            &FetchAdmissionPolicy::default(),
            false,
            root,
            &runtime,
            &cancellation,
        )
        .await;
        runtime.shutdown().await;
        result.unwrap();
        let mut response = BufReader::new(Cursor::new(&output[1..]));
        while read_packet(&mut response, &cancellation).await.unwrap() != Packet::Flush {}
        assert_eq!(
            read_packet(&mut response, &cancellation).await.unwrap(),
            Packet::Data(b"acknowledgments\n".to_vec())
        );
        assert_eq!(
            read_packet(&mut response, &cancellation).await.unwrap(),
            Packet::Data(b"ready\n".to_vec())
        );
        assert_eq!(
            read_packet(&mut response, &cancellation).await.unwrap(),
            Packet::Delimiter
        );
        assert_eq!(
            read_packet(&mut response, &cancellation).await.unwrap(),
            Packet::Data(b"packfile\n".to_vec())
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn complete_view_promotion_keeps_advertised_capsule_ref_state() {
    let (layout, _, tip) = Box::pin(fixture(false, true)).await;
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let capture = crab_read::capsule_protocol::CapsuleRepositoryCapture::from_root(
        layout.clone(),
        root.clone(),
    )
    .await
    .unwrap();
    let mut view = capture
        .metadata_view(crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: LIMIT,
            max_frontier_bytes: LIMIT,
        })
        .await
        .unwrap();
    let expected = view.git_visibility_index().await.unwrap();
    let snapshot = view.git_snapshot().unwrap();
    assert_eq!(view.take_git_visibility_index().await.unwrap(), expected);
    assert!(view.layered_checkpoint().unwrap().is_control_only());
    assert_eq!(view.git_visibility_index().await.unwrap(), expected);
    assert_eq!(view.git_snapshot().unwrap(), snapshot);
    let root_digest = root.record().digest().to_owned();
    let (client, server) = tokio::io::duplex(8192);
    let server_layout = layout.clone();
    let server = Box::pin(async move {
        let (input, mut output) = tokio::io::split(server);
        let runtime = Arc::new(RemoteGitRuntime::default());
        let result = Box::pin(serve(
            &mut BufReader::new(input),
            &mut output,
            server_layout.store(),
            server_layout.repo_prefix(),
            &[],
            &FetchAdmissionPolicy::default(),
            false,
            root,
            &runtime,
            &CancellationToken::new(),
        ))
        .await;
        runtime.shutdown().await;
        result
    });
    let client = Box::pin(async move {
        let (input, mut output) = tokio::io::split(client);
        let mut input = BufReader::new(input);
        let cancellation = CancellationToken::new();
        assert_eq!(input.read_u8().await.unwrap(), b'\n');
        while read_packet(&mut input, &cancellation).await.unwrap() != Packet::Flush {}
        let mut discovery = packet(b"command=ls-refs\n");
        discovery.extend_from_slice(b"0001");
        discovery.extend(packet(b"symrefs\n"));
        discovery.extend_from_slice(b"0000");
        output.write_all(&discovery).await.unwrap();
        let mut advertised = Vec::new();
        loop {
            match read_packet(&mut input, &cancellation).await.unwrap() {
                Packet::ResponseEnd => break,
                Packet::Data(bytes) => advertised.extend(bytes),
                Packet::Flush => {}
                other => panic!("unexpected discovery packet: {other:?}"),
            }
        }
        assert!(
            String::from_utf8(advertised)
                .unwrap()
                .contains(&tip.to_string())
        );
        let advanced = Box::pin(publish_commit(
            &layout,
            "refs/heads/main",
            Some(tip),
            false,
            "concurrent",
        ))
        .await;
        assert_eq!(
            crab_write::capsule_protocol::open_root(&layout)
                .await
                .unwrap()
                .record()
                .digest(),
            root_digest
        );
        let mut fetch = packet(b"command=fetch\n");
        fetch.extend_from_slice(b"0001");
        fetch.extend(packet(format!("want {tip}\n").as_bytes()));
        fetch.extend(packet(b"done\n"));
        fetch.extend_from_slice(b"0000");
        output.write_all(&fetch).await.unwrap();
        let mut response = Vec::new();
        input.read_to_end(&mut response).await.unwrap();
        (response, advanced)
    });
    let (result, (response, advanced)) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(server, client)
    })
    .await
    .unwrap();
    assert!(
        result.is_ok(),
        "advertised Capsule snapshot was replaced: {result:?}"
    );
    let cancellation = CancellationToken::new();
    let mut response = BufReader::new(Cursor::new(response));
    assert_eq!(
        read_packet(&mut response, &cancellation).await.unwrap(),
        Packet::Data(b"packfile\n".to_vec())
    );
    let mut pack = Vec::new();
    loop {
        match read_packet(&mut response, &cancellation).await.unwrap() {
            Packet::Data(bytes) => {
                assert_eq!(bytes[0], 1);
                pack.extend_from_slice(&bytes[1..]);
            }
            Packet::Flush => break,
            other => panic!("unexpected pack packet: {other:?}"),
        }
    }
    assert_eq!(&pack[..12], b"PACK\0\0\0\x02\0\0\0\x03");
    assert_eq!(
        &pack[pack.len() - 20..],
        Sha1::digest(&pack[..pack.len() - 20]).as_slice()
    );
    // The Git inspection owns this repository; sibling helper overrides must
    // not redirect its init, index-pack or cat-file subprocesses.
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let directory = tempfile::tempdir().unwrap();
    let repository = directory.path();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--bare", "--quiet"])
            .arg(repository)
            .status()
            .unwrap()
            .success()
    );
    let mut command = std::process::Command::new("git")
        .args(["index-pack", "--stdin", "--strict"])
        .current_dir(repository)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut command.stdin.take().unwrap(), &pack).unwrap();
    assert!(command.wait().unwrap().success());
    for (oid, expected) in [(tip, true), (advanced, false)] {
        let result = std::process::Command::new("git")
            .args(["cat-file", "-e", &oid.to_string()])
            .current_dir(repository)
            .output()
            .unwrap();
        assert_eq!(result.status.success(), expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn linked_discovery_defers_ranges_and_fetch_reuses_verified_pages() {
    use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let ranges = Arc::new(AtomicUsize::new(0));
    let observed = ranges.clone();
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_target_identity([7; 32])
        .with_read_request_observer(Arc::new(move |kind| {
            if matches!(kind, crab_storage::StorageReadKind::Range) {
                observed.fetch_add(1, Ordering::Relaxed);
            }
        }));
    let name = "refs/heads/main";
    let layout = StoreLayout::new(store.clone(), "repositories/linked".into());
    let root = crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), name)
        .await
        .unwrap();
    let mut tip = None;
    for i in 0..7 {
        tip = Some(Box::pin(publish_commit(&layout, name, tip, false, &i.to_string())).await);
    }
    let tip = tip.unwrap();
    let limits = CapsuleReadLimits {
        max_capsule_bytes: LIMIT,
        max_frontier_bytes: LIMIT,
    };
    ranges.store(0, Ordering::Relaxed);
    let baseline = CapsuleRepositoryCapture::from_root(layout.clone(), root.clone())
        .await
        .unwrap();
    let pages = ranges.load(Ordering::Relaxed);
    assert_eq!(pages, 2);
    baseline.tip_bound_control_view(limits).await.unwrap();
    let uncached = ranges.swap(0, Ordering::Relaxed);

    let cached = StoreLayout::new(
        store.with_verified_read_cache(crab_storage::VerifiedReadCache::new(1 << 20)),
        layout.repo_prefix().to_owned(),
    );
    let (refs, history) = CapsuleRepositoryCapture::advertise(cached, root.clone())
        .await
        .unwrap();
    assert_eq!(refs.refs()[name], tip.to_string());
    assert_eq!(ranges.load(Ordering::Relaxed), 0);
    Box::pin(publish_commit(
        &layout,
        name,
        Some(tip),
        false,
        "racing update",
    ))
    .await;
    ranges.store(0, Ordering::Relaxed);
    let capture = history.await.unwrap();
    let view = capture.tip_bound_control_view(limits).await.unwrap();
    assert_eq!(view.refs()[name], tip.to_string());
    let fetched = ranges.load(Ordering::Relaxed);
    assert!(
        fetched + pages <= uncached,
        "uncached {uncached}, fetched {fetched}"
    );
    let transitions = view
        .tip_bound_transitions(&[name.to_owned()])
        .await
        .unwrap();
    assert_eq!(transitions[name].len(), 7);
    assert_eq!(ranges.load(Ordering::Relaxed), fetched);

    // Billing replays canonical head bytes after later pushes. The decoded
    // heads have no in-memory history and must retain the earlier tip.
    let receipts = baseline
        .committed_ref_heads()
        .map(|head| {
            let wire = head.unwrap().encode().unwrap();
            crab_metadata::capsule_protocol::CapsuleRefHead::decode(&wire).unwrap()
        })
        .collect::<Vec<_>>();
    let replay = Box::pin(
        crab_read::capsule_protocol::open_view_from_committed_frontier(
            &layout, root, &receipts, limits,
        ),
    )
    .await
    .unwrap();
    assert_eq!(replay.refs()[name], tip.to_string());
    assert_eq!(replay.ref_capsule_count(name), 7);
}

#[tokio::test(flavor = "multi_thread")]
async fn checkpoint_skips_history_write_until_next_linked_push() {
    let store =
        Store::new(Arc::new(object_store::memory::InMemory::new())).with_target_identity([7; 32]);
    let prefix = "repositories/covered";
    let name = "refs/heads/main";
    let layout = StoreLayout::new(store.clone(), prefix.to_owned());
    let cancellation = CancellationToken::new();
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), name)
        .await
        .unwrap();
    let seed = Box::pin(publish_commit(&layout, name, None, false, "seed")).await;
    Box::pin(crab_remote::checkpoint::publish_capsule_checkpoint(
        &layout,
        0,
        LIMIT,
        &cancellation,
    ))
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = crab_cache_store::CachingStore::new_with_local_cache(
        store,
        crab_cache_store::CacheConfig::default(),
        Arc::new(crab_cache::LocalCache::new(dir.path().join("cache"))),
    )
    .unwrap();
    let runtime = Arc::new(RemoteGitRuntime::default());
    for pending in [false, true] {
        if pending {
            Box::pin(publish_commit(&layout, name, Some(seed), false, "next")).await;
        }
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        let (reader, mut history) = cache.fetch_session(prefix);
        assert!(history.is_some());
        Box::pin(serve_admitted(
            &mut history,
            &mut BufReader::new(Cursor::new(Vec::<u8>::new())),
            &mut Vec::new(),
            &reader,
            prefix,
            &[],
            &FetchAdmissionPolicy::default(),
            false,
            root,
            &Arc::new(tokio::sync::Mutex::new(None)),
            &runtime,
            &cancellation,
        ))
        .await
        .unwrap();
        assert_eq!(history.is_some(), pending);
    }
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reopened_fetch_reads_only_the_new_linked_transition() {
    use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let store =
        Store::new(Arc::new(object_store::memory::InMemory::new())).with_target_identity([7; 32]);
    let name = "refs/heads/main";
    let prefix = "repositories/reopen";
    let layout = StoreLayout::new(store.clone(), prefix.to_owned());
    let root = crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), name)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut tip = None;
    for i in 1..=8 {
        tip = Some(Box::pin(publish_commit(&layout, name, tip, false, &i.to_string())).await);
        if i < 7 {
            continue;
        }
        let (reader, history) = crab_cache_store::CachingStore::new_with_local_cache(
            store.clone(),
            crab_cache_store::CacheConfig::default(),
            Arc::new(crab_cache::LocalCache::new(dir.path().join("cache"))),
        )
        .unwrap()
        .fetch_session(prefix);
        let ranges = Arc::new(AtomicUsize::new(0));
        let observed = ranges.clone();
        let reader = reader
            .with_read_request_observer(Arc::new(move |kind| {
                if matches!(kind, crab_storage::StorageReadKind::Range) {
                    observed.fetch_add(1, Ordering::Relaxed);
                }
            }))
            .with_verified_read_cache(
                crab_storage::VerifiedReadCache::new(1 << 20).with_local_capsules(prefix),
            );
        let capture = CapsuleRepositoryCapture::from_root(
            StoreLayout::new(reader, prefix.to_owned()),
            root.clone(),
        )
        .await
        .unwrap();
        let view = capture
            .tip_bound_control_view(CapsuleReadLimits {
                max_capsule_bytes: LIMIT,
                max_frontier_bytes: LIMIT,
            })
            .await
            .unwrap();
        let transitions = view
            .tip_bound_transitions(&[name.to_owned()])
            .await
            .unwrap();
        assert_eq!(transitions[name].len(), i);
        assert_eq!(view.refs()[name], tip.unwrap().to_string());
        assert_eq!(ranges.load(Ordering::Relaxed), if i == 7 { 14 } else { 2 });
        history.unwrap().finish().await;
    }
}
