use super::*;
use crate::iceberg::{dependencies::versions::Provider, tree};
use crab_storage::Store;
use object_store::ObjectStoreExt;

#[tokio::test(flavor = "multi_thread")]
async fn publication_rechecks_both_objects_before_reusing_a_projection() {
    verify_reuse("iceberg-index", Provider::tables(None), [7; 32]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated RustFS bucket with versioning enabled"]
async fn versioned_rustfs_rechecks_both_objects_before_reusing_a_projection() {
    let (origin, prefix) = crate::tests::http::rustfs_bucket("iceberg-index");
    let target = *origin.target_identity().unwrap();
    verify_reuse(&prefix, Provider::tables(Some(&origin)), target).await;
}

async fn verify_reuse(prefix: &str, provider: Provider, target: [u8; 32]) {
    let provider = Arc::new(provider);
    let store = Store::new(provider.clone()).with_target_identity(target);
    let h = Harness::with_ci_key_store(prefix, store.clone()).await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let namespaces = format!("{prefix}/namespaces");
    let (status, _) = call(
        &h,
        &key,
        Method::POST,
        &namespaces,
        Some(json!({"namespace":["analytics"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tables = format!("{namespaces}/analytics/tables");
    let mut body = create("events");
    body["properties"]["format-version"] = json!("3");
    let (status, table) = call(&h, &key, Method::POST, &tables, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    let root = table["metadata"]["location"].as_str().unwrap();
    let data = format!("{root}/data/rows.parquet");
    let dv = format!("{root}/data/deletes.puffin");
    let rows: Vec<i64> = (0..20_000).collect();
    let parquet = parquet_columns(
        "message t { REQUIRED INT64 id = 1; REQUIRED INT64 _row_id = 2147483540; REQUIRED INT64 _last_updated_sequence_number = 2147483539; }",
        &[&rows, &rows, &vec![1; rows.len()]],
    );
    assert!(parquet.len() > 65536);
    let puffin = vector_bytes(&data, 0);
    let files = manifest_records(&[(&data, 1, 0, parquet.len() as i64)], rows.len() as i64);
    let deletes = vector_manifest(&data, &dv, &puffin);
    let m = format!("{root}/metadata/files.avro");
    let d = format!("{root}/metadata/deletes.avro");
    let list = manifest_list(
        &[(&m, files.len() as i64, 0), (&d, deletes.len() as i64, 1)],
        true,
        1,
        0,
    );
    let mut change = append(&table, 1, None);
    let snapshot = &mut change["updates"][0]["snapshot"];
    snapshot["first-row-id"] = json!(0);
    snapshot["added-rows"] = json!(rows.len());
    let manifest_list = snapshot["manifest-list"].as_str().unwrap();
    for (location, bytes) in [
        (data.as_str(), &parquet),
        (&dv, &puffin),
        (&m, &files),
        (&d, &deletes),
        (manifest_list, &list),
    ] {
        let url = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        let (status, body) = text(signed(&h, Method::PUT, &url, bytes, &key)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let endpoint = format!("{tables}/events");
    provider.take_requests();
    let (status, body) = call(&h, &key, Method::POST, &endpoint, Some(change)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (gets, _) = provider.take_requests();
    assert!(
        gets >= 3,
        "cold reads must include the Parquet header, tail and vector"
    );
    let update =
        async |id: i64, value: &str| {
            call(&h, &key, Method::POST, &endpoint, Some(json!({
            "requirements": [{"type": "assert-ref-snapshot-id","ref":"main","snapshot-id":id}],
            "updates":[{"action":"set-properties","updates":{"test":value}}]
        }))).await
        };
    let (status, body) = update(1, "cached").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["metadata"]["properties"]["test"], "cached");
    assert_eq!(provider.take_requests(), (0, 2));

    // Simulate same-length replacements below the create-only S3 API.
    // A stale summary would accept either invalid publication.
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let object = |name: &str| {
        repo.layout
            .table_path(&tree::storage_key(repo.id, name).unwrap())
    };
    let browse = "/api/repos/team/private/tables?rev=dev&namespace=analytics&table=events";
    let before = h.json(browse, &alice).await;
    // Byte four starts the first ordinary column page. Destroying its
    // header preserves the magic, footer, lengths and both lineage chunks.
    for (location, bytes, offset) in [
        (&dv, &puffin, 0),
        (&data, &parquet, 0),
        (&data, &parquet, 4),
    ] {
        let mut corrupt = bytes.clone();
        corrupt[offset] = 0;
        store
            .inner()
            .put(&object(location), corrupt.into())
            .await
            .unwrap();
        let (status, body) = update(1, "invalid").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(h.json(browse, &alice).await["commit"], before["commit"]);
        store
            .inner()
            .put(&object(location), bytes.clone().into())
            .await
            .unwrap();
    }
    let (status, body) = update(1, "restored").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        preview_deletes(&h, &alice, &h.json(browse, &alice).await).await,
        vec![vec![0]]
    );
    store.delete(&object(&dv)).await.unwrap();
    let (status, body) = update(1, "missing").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // A successful sorted rewrite can reuse its comparison after the
    // provider confirms all generations. Changing just the user values
    // keeps both lineage columns valid but must invalidate that receipt.
    store
        .inner()
        .put(&object(&dv), puffin.into())
        .await
        .unwrap();
    let sorted: Vec<i64> = rows[1..].iter().rev().copied().collect();
    let rewrite = |values: &[i64]| {
        parquet_columns(
            "message t { REQUIRED INT64 _row_id = 2147483540; REQUIRED INT64 id = 1; REQUIRED INT64 _last_updated_sequence_number = 2147483539; }",
            &[&sorted, values, &vec![1; sorted.len()]],
        )
    };
    let result = rewrite(&sorted);
    let output = format!("{root}/data/sorted.parquet");
    let manifest = format!("{root}/metadata/sorted.avro");
    let files = manifest_records(&[(&output, 1, 0, result.len() as i64)], sorted.len() as i64);
    let list = manifest_list_at(
        &[(&manifest, files.len() as i64, 0)],
        Some(rows.len() as i64),
        2,
        0,
    );
    let mut change = append(&table, 2, Some(1));
    let snapshot = &mut change["updates"][0]["snapshot"];
    snapshot["summary"]["operation"] = json!("replace");
    snapshot["first-row-id"] = json!(rows.len());
    snapshot["added-rows"] = json!(sorted.len());
    for (location, bytes) in [
        (output.as_str(), &result),
        (&manifest, &files),
        (snapshot["manifest-list"].as_str().unwrap(), &list),
    ] {
        let url = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        let (status, body) = text(signed(&h, Method::PUT, &url, bytes, &key)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, body) = call(&h, &key, Method::POST, &endpoint, Some(change)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    provider.take_requests();
    let (status, body) = update(2, "reuse-rewrite").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(provider.take_requests(), (0, 3));
    let before = h.json(browse, &alice).await;
    let mut changed = sorted.clone();
    changed.swap(1023, 1024);
    let corrupt = rewrite(&changed);
    assert_eq!(corrupt.len(), result.len());
    store
        .inner()
        .put(&object(&output), corrupt.into())
        .await
        .unwrap();
    let (status, body) = update(2, "changed-values").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("rewrite changed live row values"),
        "{body}"
    );
    assert_eq!(h.json(browse, &alice).await["commit"], before["commit"]);
    h.close().await;
}
