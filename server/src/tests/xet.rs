//! Native Crab content checked in as Xet fixtures, and capsule publication
//! that commits their catalog the way a `crab` push does.

use bytes::Bytes;
use crab_metadata::{
    capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
        CapsuleVisibilityDelta, FileCatalogEntry, PointerCatalog, ShardCatalogEntry,
        XorbCatalogEntry, XorbChunkEntry,
    },
    git_visibility::GitVisibilityEdit,
};
use crab_storage::{Store, StoreLayout};
use std::collections::BTreeMap;

use super::git;

// Serialized by XorbBuilder and PushShardSession. Each xorb contains one
// chunk, whose Xet hash is also the xorb hash.
pub(crate) const SOURCE_FILE: XetFixture = XetFixture {
    content: b"large file from the source repository",
    file_key: "6f1c6b951cec7df96d5054fd476fdbfdfdebdf26d37446fa6245b12337774dc8",
    xorb_hash: "9a4f7e8b495e9d7252e8d666e6003e0a8fa891b1949cee98b04bca6b273dd80f",
    shard_hash: "67b20323925b2671f9c5289b93b71f6a9916d9c743b2ea5c902f139d3d3dcfc2",
    xorb: include_bytes!("fixtures/xet/source.xorb"),
    shard: include_bytes!("fixtures/xet/source.shard"),
};

pub(crate) const UNRELATED_FILE: XetFixture = XetFixture {
    content: b"catalog entry outside the forked history",
    file_key: "b7c02a7ed1d3671b1cbe76d8ae41826597bbbea37d1f0af7dfdd769f0b28f054",
    xorb_hash: "59f28017a27f33d6597b227d7ac0710f8e9620304303da138eeb046b096129cf",
    shard_hash: "0c960bdadeaa9fe97df6b35dfe32b36e02bb70ff146e00abb3fb1948aed783a3",
    xorb: include_bytes!("fixtures/xet/unrelated.xorb"),
    shard: include_bytes!("fixtures/xet/unrelated.shard"),
};

pub(crate) struct XetFixture {
    pub(crate) content: &'static [u8],
    pub(crate) file_key: &'static str,
    pub(crate) xorb_hash: &'static str,
    pub(crate) shard_hash: &'static str,
    pub(crate) xorb: &'static [u8],
    pub(crate) shard: &'static [u8],
}

impl XetFixture {
    pub(crate) fn pointer(&self, size: usize, shard_hint: &str) -> String {
        let hash = blake3::hash(self.content);
        format!(
            "version https://crab.build/spec/v1\nfile-hash {hash}\nsize {size}\nshard-hint {shard_hint}\n"
        )
    }

    pub(crate) async fn stage(&self, layout: &StoreLayout<Store>, catalog: &mut PointerCatalog) {
        let size = u32::try_from(self.content.len()).unwrap();
        catalog
            .insert_xorb(
                self.xorb_hash.to_owned(),
                XorbCatalogEntry::new(
                    self.xorb.len() as u64,
                    blake3::hash(self.xorb).to_hex().to_string(),
                    vec![XorbChunkEntry::new(self.xorb_hash, size)],
                ),
            )
            .unwrap();
        catalog
            .insert_shard(
                self.shard_hash.to_owned(),
                ShardCatalogEntry::new(self.shard.len() as u64, vec![self.xorb_hash.to_owned()]),
            )
            .unwrap();
        catalog
            .insert_file(
                self.file_key.to_owned(),
                FileCatalogEntry::new(u64::from(size), self.shard_hash),
            )
            .unwrap();
        layout
            .store()
            .put(
                &layout.xorb_path(self.xorb_hash),
                Bytes::from_static(self.xorb),
            )
            .await
            .unwrap();
        layout
            .store()
            .put(
                &layout.shard_path(self.shard_hash),
                Bytes::from_static(self.shard),
            )
            .await
            .unwrap();
    }
}

/// Publishes `history` at ref `name` with `catalog` as its pointer catalog.
pub(crate) async fn publish_history(
    layout: &StoreLayout<Store>,
    name: &str,
    history: git::GitHistory,
    catalog: PointerCatalog,
) -> String {
    let head = history.oids[0].clone();
    let base = crab_metadata::capsule_protocol::load_root(layout)
        .await
        .unwrap();
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(name, None, Some(head.clone()), None)],
    )
    .unwrap();
    let visible = CapsuleVisibilityDelta::new(BTreeMap::from([(
        name.to_owned(),
        GitVisibilityEdit::from_replacement_objects(None, head.clone(), history.object_ids),
    )]))
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![history.pack],
        vec![
            CapsuleSection::new(
                CapsuleSectionKind::CatalogDelta,
                catalog.encode_delta().unwrap(),
            ),
            CapsuleSection::new(
                CapsuleSectionKind::VisibilityDelta,
                visible.encode().unwrap(),
            ),
        ],
    )
    .unwrap();
    crab_write::capsule_protocol::publish(layout, base, &transaction, capsule)
        .await
        .unwrap();
    head
}

/// Prepare and upload one native fixture using the repository's content catalog.
pub(crate) async fn stage_native_file(
    layout: &StoreLayout<Store>,
    input: &std::path::Path,
    scratch: &std::path::Path,
) -> (Vec<u8>, PointerCatalog) {
    use crab_remote::prepare::{HydratedSource, NativeSource, prepare_native_content};

    let size = input.metadata().unwrap().len();
    let cancel = tokio_util::sync::CancellationToken::new();
    let (content, mut pointers) = prepare_native_content(
        &[NativeSource::Hydrated(HydratedSource {
            path: input.to_owned(),
            descriptor: None,
            size,
            expected_hash: None,
        })],
        scratch,
        size + 16 * 1024 * 1024,
        &cancel,
    )
    .await
    .unwrap();
    let catalog = content.pointer_catalog();
    let mut directories = vec![scratch.to_owned()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                directories.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "xorb")
            {
                let hash = path.file_stem().unwrap().to_str().unwrap();
                let bytes = tokio::fs::read(&path).await.unwrap();
                assert_eq!(
                    blake3::hash(&bytes).to_hex().as_str(),
                    catalog.xorbs()[hash].body_digest()
                );
                layout
                    .store()
                    .put(&layout.xorb_path(hash), bytes.into())
                    .await
                    .unwrap();
            }
        }
    }
    assert_eq!(content.shards().len(), 1);
    let hash = catalog.shards().keys().next().unwrap();
    let body = tokio::fs::read(scratch.join("native-shard-0"))
        .await
        .unwrap();
    assert_eq!(
        blake3::hash(&body).as_bytes(),
        content.shards()[0].body_hash()
    );
    layout
        .store()
        .put(&layout.shard_path(hash), body.into())
        .await
        .unwrap();
    (pointers.remove(0), catalog.clone())
}
