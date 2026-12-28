use tokio_util::sync::CancellationToken;

use super::{build, window};
use crate::api::datasets::{
    index::{Compression, Format, Options},
    rows::where_fixture,
};

#[test]
fn where_windows_match_the_model_for_every_operator_and_order() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("source.parquet");
    std::fs::write(&source, where_fixture::parquet(&where_fixture::batch())).unwrap();
    build(
        scratch.path(),
        &[source],
        Format::Parquet,
        Compression::None,
        &Options::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    let path = scratch.path().join("rows.sqlite");
    let mut wrong = Vec::new();
    for case in where_fixture::cases() {
        let (rows, total) = window(
            &path,
            case.selection,
            case.skip,
            case.length,
            CancellationToken::new(),
        )
        .unwrap();
        let found = (rows.iter().map(|row| row.row_idx).collect(), total);
        if found != case.expected {
            wrong.push((case.name, found, case.expected));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
