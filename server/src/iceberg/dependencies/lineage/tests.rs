use super::*;

#[test]
fn compressed_check_matches_enumerating_live_rows() {
    // Four rows across two files. Each position inherits or carries
    // one of four explicit IDs and may independently be deleted.
    for encoded in 0..625 {
        for deletes in 0..16 {
            let mut choices = encoded;
            let mut ids = std::collections::BTreeSet::new();
            let mut expected = true;
            let mut actual = true;
            let mut files = Vec::new();
            for base in [0_u64, 2] {
                let mut file = Rows::default();
                for pos in 0..2 {
                    let choice = choices % 5;
                    choices /= 5;
                    let id = (choice != 4).then_some(choice);
                    if deletes & (1 << (base + pos)) != 0 {
                        Arc::make_mut(&mut file.deleted).insert(pos);
                    } else {
                        expected &= ids.insert(id.unwrap_or(base + pos));
                    }
                    if let Some(id) = id {
                        actual &= file.record(pos, Some(id), None).is_ok();
                    }
                }
                files.push((base, 2, Arc::new(file)));
            }
            files.reverse();
            actual &= unique(files).is_ok();
            assert_eq!(actual, expected, "ids={encoded} deleted={deletes}");
        }
    }
}

#[tokio::test]
async fn deletion_mask_uses_absolute_positions_across_row_groups_batches_and_nulls() {
    use object_store::{memory::InMemory, path::Path};
    use parquet::{
        data_type::Int64Type, file::writer::SerializedFileWriter,
        schema::parser::parse_message_type,
    };
    let schema = parse_message_type("message t { OPTIONAL INT64 a = 2147483540; }").unwrap();
    let mut writer =
        SerializedFileWriter::new(Vec::new(), Arc::new(schema), Default::default()).unwrap();
    for nulls in [0, 8193] {
        let mut group = writer.next_row_group().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        let mut levels = vec![0; nulls];
        levels.push(1);
        column
            .typed::<Int64Type>()
            .write_batch(&[0], Some(&levels), None)
            .unwrap();
        column.close().unwrap();
        group.close().unwrap();
    }
    let bytes = writer.into_inner().unwrap();
    let store = Store::new(Arc::new(InMemory::new()));
    let path = Path::from("groups.parquet");
    let claim = physical::Claim {
        format: physical::Format::Parquet,
        rows: 8195,
        size: bytes.len() as u64,
        file_sequence: 1,
        content: 0,
    };
    store.put(&path, bytes.into()).await.unwrap();
    for (position, valid) in [(8193, false), (8194, true), (0, true)] {
        let mut rows = Rows::default();
        Arc::make_mut(&mut rows.deleted).insert(position);
        let result = physical::verify(
            &store,
            &super::super::source::Source::new(&store, path.clone(), claim.size),
            path.as_ref(),
            claim,
            8195,
            rows,
            Default::default(),
        )
        .await;
        assert_eq!(
            result.is_ok(),
            valid,
            "deleted position {position}: {result:?}"
        );
    }
}

#[test]
fn a_high_deleted_position_releases_only_its_own_inherited_id() {
    let high = (1_u64 << 32) + 7;
    let mut old = Rows::default();
    Arc::make_mut(&mut old.deleted).insert(high);
    let old = Arc::new(old);
    for (id, valid) in [(high, true), (7, false)] {
        let mut replacement = Rows::default();
        replacement.record(0, Some(id), None).unwrap();
        assert_eq!(
            unique(vec![
                (0, high + 1, old.clone()),
                (high + 1, 1, Arc::new(replacement))
            ])
            .is_ok(),
            valid
        );
    }
}
