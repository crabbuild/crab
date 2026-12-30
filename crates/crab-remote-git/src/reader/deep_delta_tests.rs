use std::io::Write as _;

use object_store::memory::InMemory;
use proptest::prelude::*;

use super::*;

/// A delta that replaces the first byte of an object with `size` bytes.
pub(crate) fn first_byte_delta(size: u16, byte: u8) -> Vec<u8> {
    let mut size_header = Vec::new();
    let mut rest = size;
    while rest >= 0x80 {
        size_header.push(rest as u8 | 0x80);
        rest >>= 7;
    }
    size_header.push(rest as u8);
    let mut delta = size_header.repeat(2);
    // Insert one byte, then copy the rest of the base from offset 1.
    delta.extend([1, byte, 0xb1, 1]);
    delta.extend((size - 1).to_le_bytes());
    delta
}

/// Blobs that differ in their first byte, each stored whole or as a delta of another.
struct Blobs {
    size: u16,
    bases: Vec<Option<u8>>,
}

impl Blobs {
    fn data(&self, blob: u8) -> Vec<u8> {
        let mut data = vec![b'x'; usize::from(self.size)];
        data[0] = blob;
        data
    }

    fn oid(&self, blob: u8) -> gix_hash::ObjectId {
        let data = self.data(blob);
        gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, &data).unwrap()
    }

    fn key(blob: u8) -> PackedEntryKey {
        (MerkleHash::default(), u64::from(blob))
    }

    fn entry(&self, blob: u8) -> RemoteGitPackedEntry {
        let base = self.bases[usize::from(blob)];
        let base_oid = base.map(|base| self.oid(base));
        let (header, data) = match base_oid {
            None => (Header::Blob, self.data(blob)),
            Some(base_id) => (
                Header::RefDelta { base_id },
                first_byte_delta(self.size, blob),
            ),
        };
        let mut bytes = Vec::new();
        let header_size = header.write_to(data.len() as u64, &mut bytes).unwrap();
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&data).unwrap();
        bytes.extend(encoder.finish().unwrap());
        let (pack_id, pack_offset) = Self::key(blob);
        RemoteGitPackedEntry {
            pack_id,
            base_locator: base.map(|base| GitObjectLocator {
                ordinal: 0,
                pack_id,
                location: GitObjectLocation {
                    pack_offset: Self::key(base).1,
                    entry_len: 1,
                    crc32: 0,
                },
                metadata: Default::default(),
            }),
            oid: self.oid(blob),
            pack_offset,
            header,
            decompressed_size: data.len() as u64,
            header_size,
            base_oid,
            bytes: bytes.into(),
            has_outside_base: false,
        }
    }

    /// Resolve these blobs while other reads leave that much memory, and count the
    /// inflated bytes.
    fn resolve(&self, requested: &[u8], memory: usize) -> (Result<Vec<GitObject>>, u64) {
        let entries = (0..self.bases.len() as u8).map(|blob| (Self::key(blob), self.entry(blob)));
        let requested = requested.iter().copied().map(Self::key);
        let requested = requested.collect::<Vec<_>>();
        // The share for spare objects is as large as all that is left.
        let total = memory * SPARE_BASE_SHARE;
        let resident = crate::resident::ResidentBudget::new(total, Arc::new(crate::NoopMetrics));
        let others = total - memory - crate::resident::OWNER_BYTES;
        let _others = resident.reserve(others).unwrap();
        let mut resolver = PackedEntryResolver::new(
            entries.collect(),
            HashMap::new(),
            &requested,
            ReaderLimits::default(),
            resident,
        );
        let resolved = resolver.resolve_many(&requested, u64::MAX, &CancellationToken::new());
        assert!(resolver.objects.is_empty(), "an object outlived its uses");
        resolved
    }
}

#[test]
fn a_chain_needs_memory_for_two_neighbours() {
    let blobs = Blobs {
        size: 60_000,
        bases: std::iter::once(None).chain((0..60).map(Some)).collect(),
    };
    let (objects, _) = blobs.resolve(&[60], 3 * usize::from(blobs.size));
    assert_eq!(objects.unwrap()[0].data, blobs.data(60));
}

#[test]
fn deltas_that_build_on_each_other_are_corrupt() {
    let blobs = Blobs {
        size: 100,
        bases: vec![Some(1), Some(0)],
    };
    let (result, _) = blobs.resolve(&[0], 1 << 20);
    assert!(matches!(
        result,
        Err(Error::Corrupt {
            stage: CorruptionStage::Delta
        })
    ));
}

proptest! {
    #[test]
    fn any_selection_decodes_each_needed_object_once(
        bases in prop::collection::vec(prop::option::of(any::<u8>()), 1..20),
        requested in prop::collection::vec(any::<u8>(), 1..20),
    ) {
        // A delta builds on an earlier blob, so that there are no cycles.
        let bases = bases.into_iter().zip(0_u8..);
        let bases = bases.map(|(base, blob)| base.and_then(|base| base.checked_rem(blob)));
        let blobs = Blobs { size: 200, bases: bases.collect() };
        let count = blobs.bases.len() as u8;
        let requested = requested.into_iter().map(|blob| blob % count).collect::<Vec<_>>();

        let (objects, inflated) = blobs.resolve(&requested, 1 << 20);
        let objects = objects.unwrap().into_iter().map(|object| object.data.to_vec());
        let expected = requested.iter().map(|blob| blobs.data(*blob));
        prop_assert_eq!(objects.collect::<Vec<_>>(), expected.collect::<Vec<_>>());

        let mut needed = HashSet::new();
        for mut blob in requested {
            while needed.insert(blob) && let Some(base) = blobs.bases[usize::from(blob)] {
                blob = base;
            }
        }
        let delta = first_byte_delta(blobs.size, 0).len() as u64;
        let sizes = needed.into_iter().map(|blob| {
            let delta = blobs.bases[usize::from(blob)].map_or(0, |_| delta);
            u64::from(blobs.size) + delta
        });
        prop_assert_eq!(inflated, sizes.sum::<u64>());
    }
}

/// A reader of one pack, whose blobs are deltas of one another except for the first.
async fn chain_reader(
    length: u8,
    max_delta_depth: usize,
) -> (Arc<RemoteGitReader>, Vec<gix_hash::ObjectId>) {
    let mut pack = b"PACK\0\0\0\x02".to_vec();
    pack.extend(u32::from(length + 1).to_be_bytes());
    let mut rows: Vec<(gix_hash::ObjectId, GitObjectLocation)> = Vec::new();
    for depth in 0..=length {
        let body = vec![b'x'; usize::from(depth) + 1];
        let oid =
            gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, &body).unwrap();
        let mut entry = Vec::new();
        let data = if depth == 0 {
            Header::Blob.write_to(1, &mut entry).unwrap();
            body
        } else {
            Header::RefDelta {
                base_id: rows.last().unwrap().0,
            }
            .write_to(6, &mut entry)
            .unwrap();
            vec![depth, depth + 1, 0x90, depth, 1, b'x']
        };
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&data).unwrap();
        entry.extend(encoder.finish().unwrap());
        rows.push((
            oid,
            GitObjectLocation {
                pack_offset: pack.len() as u64,
                entry_len: entry.len() as u64,
                crc32: gix_features::hash::crc32(&entry),
            },
        ));
        pack.extend(entry);
    }
    let checksum: [u8; 20] = Sha1::digest(&pack).into();
    let pack_data_end = pack.len() as u64;
    pack.extend_from_slice(&checksum);
    let pack_id = MerkleHash::from_hex(blake3::hash(&pack).to_hex().as_str()).unwrap();
    let pack_size = pack.len() as u64;
    let store = Store::new(Arc::new(InMemory::new()));
    store
        .put(&repo_pack_path("repository", &pack_id), Bytes::from(pack))
        .await
        .unwrap();
    let identity = RepositoryIdentity::new("memory", "repository", 1).unwrap();
    let mut indexed = rows.clone();
    indexed.sort_unstable_by_key(|(oid, _)| *oid);
    let mut offset_order = (0..indexed.len() as u32).collect::<Vec<_>>();
    offset_order.sort_unstable_by_key(|position| indexed[*position as usize].1.pack_offset);
    let index = Arc::new(PackIndex {
        _reservation: None,
        object_ids: indexed.iter().map(|row| row.0).collect(),
        pack_offsets: indexed.iter().map(|row| row.1.pack_offset).collect(),
        crc32: indexed.iter().map(|row| row.1.crc32).collect(),
        offset_order,
        pack_data_end,
        pack_checksum: checksum,
        external_delta_bases: Vec::new(),
        kinds: Default::default(),
        source_bytes: 1072 + indexed.len() as u64 * 28,
    });
    let runtime = Arc::new(RemoteGitRuntime::default());
    let key = crate::runtime::PackIndexCacheKey::new(&identity, pack_id);
    runtime.insert_pack_index(key, index).await;
    let mut reader = RemoteGitReader::from_pinned(
        store,
        "repository",
        [GitPackInventoryEntry {
            pack_id,
            object_count: rows.len() as u64,
            pack_size,
        }],
        ReaderLimits {
            max_delta_depth,
            ..Default::default()
        },
        runtime,
        identity,
        1,
    )
    .unwrap();
    reader.inline_locators = Some(Arc::new(
        rows.iter()
            .enumerate()
            .map(|(index, (oid, location))| {
                (
                    oid.as_bytes().try_into().unwrap(),
                    GitObjectLocator {
                        ordinal: index as u32,
                        pack_id,
                        location: *location,
                        metadata: Default::default(),
                    },
                )
            })
            .collect(),
    ));
    let oids = rows.into_iter().map(|(oid, _)| oid).collect();
    (Arc::new(reader), oids)
}

async fn read_blob(
    reader: &Arc<RemoteGitReader>,
    oid: gix_hash::ObjectId,
    is_batch: bool,
) -> Result<RemoteGitObject> {
    let session = GitObjectLocatorSession::without_catalog();
    let budget = OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
    let cancel = CancellationToken::new();
    let result = if is_batch {
        let oids = [oid];
        let objects = reader.read_many_with_session(&session, &oids, 1, &budget, &cancel);
        objects.await.map(|mut objects| objects.remove(0))
    } else {
        reader
            .read_with_session(&session, oid, &budget, &cancel)
            .await
    };
    session.close().await.unwrap();
    result
}

#[tokio::test]
async fn an_object_lists_what_a_read_builds_first_unless_that_is_long() {
    for (length, is_batch) in [0, 1, 8, 9]
        .into_iter()
        .flat_map(|length| [(length, false), (length, true)])
    {
        let (reader, oids) = chain_reader(length, 128).await;
        let (target, bases) = oids.split_last().unwrap();
        let bases = bases.iter().rev().copied().collect::<Vec<_>>();
        let expected = (length <= 8).then_some(bases);
        for place in ["storage", "cache"] {
            let object = read_blob(&reader, *target, is_batch).await.unwrap();
            assert_eq!(
                object.chain.as_deref(),
                expected.as_deref(),
                "length={length}, is_batch={is_batch}, place={place}"
            );
        }
        reader.runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn deep_delta_reads_fit_the_default_worker_stack_and_preserve_depth_limits() {
    const DEPTH: u8 = 64;
    for (maximum, batch) in [
        (usize::from(DEPTH), false),
        (usize::from(DEPTH), true),
        (usize::from(DEPTH) - 1, false),
        (usize::from(DEPTH) - 1, true),
    ] {
        let (reader, oids) = chain_reader(DEPTH, maximum).await;
        let target = *oids.last().unwrap();
        let runtime = reader.runtime.clone();
        // Poll on a default Tokio worker, rather than the test runner's larger
        // stack. A boxed recursive future still recursively polls its children.
        let read = tokio::spawn(async move { read_blob(&reader, target, batch).await });
        let result = read.await.unwrap();
        runtime.shutdown().await;
        if maximum == usize::from(DEPTH) {
            assert_eq!(
                result.unwrap().data.as_ref(),
                vec![b'x'; usize::from(DEPTH) + 1]
            );
        } else {
            assert!(
                matches!(
                    result,
                    Err(Error::LimitExceeded {
                        limit: "delta depth",
                        ..
                    })
                ),
                "{result:?}"
            );
        }
    }
}
