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
    let metadata = body["metadata-location"].as_str().unwrap();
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
        if offset == 4 {
            let (status, answer) = call(
                &h,
                &key,
                Method::POST,
                &format!("{namespaces}/analytics/register"),
                Some(json!({"name":"imported", "metadata-location":metadata})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
            assert!(
                answer.to_string().contains("Invalid Iceberg file"),
                "{answer}"
            );
            reject_damaged_promotion(&h, &alice).await;
        }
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
    let commit = before["commit"].as_str().unwrap();
    let page = format!(
        "/api/repos/team/private/tables?rev={commit}&namespace=analytics&table=events&snapshot_offset=1"
    );
    let older = h.json(&page, &alice).await;
    assert_eq!(older["table"]["snapshots"].as_array().unwrap().len(), 1);
    assert_eq!(provider.take_requests(), (0, 0), "history read data files");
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

// Both promotions point to an already-known commit. Reusing its Git objects
// must not bypass validation of the table's current storage generation.
async fn reject_damaged_promotion(h: &Harness, alice: &str) {
    use crate::tests::git::{git, success};
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            alice,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(token["token"].as_str()).unwrap();
    let checkout = tempfile::tempdir().unwrap();
    let path = checkout.path();
    success(path, &["init", "-q", "--object-format=sha1"]).await;
    assert!(
        git(path, &["fetch", remote.as_str(), "refs/heads/dev"])
            .await
            .status
            .success()
    );
    let root = success(path, &["rev-list", "--max-parents=0", "FETCH_HEAD"]).await;
    let base = "refs/heads/landing";
    assert!(
        git(path, &["push", remote.as_str(), &format!("{root}:{base}")])
            .await
            .status
            .success()
    );
    let pulls = "/api/repos/team/private/pulls";
    h.write(
        Method::POST,
        pulls,
        alice,
        json!({
            "request_id":Uuid::now_v7(), "title":"Publish table", "body":"",
            "base_ref":base, "head_ref":"refs/heads/dev",
        }),
    )
    .await
    .error_for_status()
    .unwrap();
    let pull = h.json(&format!("{pulls}/1"), alice).await;
    assert_eq!(pull["base_oid"], root);
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let pushed = git(
        path,
        &["push", remote.as_str(), &format!("FETCH_HEAD:{base}")],
    )
    .await;
    assert!(!pushed.status.success());
    assert!(String::from_utf8_lossy(&pushed.stderr).contains("Invalid Iceberg file"));
    assert_eq!(
        repo.ref_oid(base).await.unwrap().as_deref(),
        Some(root.as_str())
    );

    let response = h
        .write(
            Method::POST,
            &format!("{pulls}/1/merge"),
            alice,
            json!({
                "request_id":Uuid::now_v7(), "method":"fast_forward", "version":pull["version"],
                "base_oid":pull["base_oid"], "head_oid":pull["head_oid"],
            }),
        )
        .await;
    let status = response.status();
    let error = response.text().await.unwrap();
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert!(
        error.contains("iceberg_publication") && error.contains("Invalid Iceberg file"),
        "{error}"
    );
    assert_eq!(
        repo.ref_oid(base).await.unwrap().as_deref(),
        Some(root.as_str())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn incremental_v2_append_rechecks_retained_versions_and_inventory() {
    use crate::iceberg::{dependencies, metadata::TableMetadata};
    let provider = Arc::new(Provider::default());
    let store = Store::new(provider.clone()).with_target_identity([3; 32]);
    let layout = crab_storage::StoreLayout::new(store.clone(), "v2-history".into());
    let repo = Uuid::now_v7();
    let request = serde_json::from_value(create("events")).unwrap();
    let mut table = TableMetadata::create(repo, Uuid::now_v7(), &request, 1).unwrap();
    let root = table.location.clone();
    let object = |location: &str| dependencies::key(repo, &layout, &root, location).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("index");
    let verify = async |table: &TableMetadata| {
        dependencies::verify(repo, &layout, table, Some(&cache)).await
    };
    for i in 1..=3 {
        let data = format!("{root}/data/{i}.parquet");
        let manifest = format!("{root}/metadata/{i}.avro");
        let list = format!("{root}/metadata/list-{i}.avro");
        let parquet = parquet_rows(&[i]);
        let entries = manifest_bytes(&[(&data, 1, 0, parquet.len() as i64)]);
        let descriptors = manifest_list(&[(&manifest, entries.len() as i64, 0)], false, i, 0);
        for (location, bytes) in [(&data, parquet), (&manifest, entries), (&list, descriptors)] {
            store.put(&object(location), bytes.into()).await.unwrap();
        }
        table.snapshots.push(serde_json::from_value(json!({
            "snapshot-id":i,"sequence-number":i,"timestamp-ms":i,"manifest-list":list,"summary":{"operation":"append"}
        })).unwrap());
        provider.take_requests();
        verify(&table).await.unwrap();
        assert_eq!(provider.take_requests(), (2, 3 * i as usize - 2));
        dependencies::verify(repo, &layout, &table, None)
            .await
            .unwrap();
        assert_eq!(provider.take_requests(), (2 * i as usize, i as usize));
        // Evict individual projections. Only the combined history receipt
        // should be needed for the next append.
        rusqlite::Connection::open(&cache)
            .unwrap()
            .execute(
                "DELETE FROM manifests WHERE id < (SELECT MAX(id) FROM manifests)",
                [],
            )
            .unwrap();
    }
    let old = object(&format!("{root}/metadata/1.avro"));
    let bytes = store.get_with_etag_bounded(&old, 1 << 20).await.unwrap().0;
    store
        .inner()
        .put(&old, vec![0; bytes.len()].into())
        .await
        .unwrap();
    assert!(verify(&table).await.is_err());
    store.inner().put(&old, bytes.into()).await.unwrap();
    verify(&table).await.unwrap();
    store
        .delete(&object(&format!("{root}/data/1.parquet")))
        .await
        .unwrap();
    assert!(verify(&table).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn paged_v2_history_requires_every_page_and_a_fresh_inventory() {
    verify_history(100, Provider::default(), [3; 32], "v2-pages".into()).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated RustFS bucket with versioning enabled"]
async fn versioned_rustfs_rebuilds_incomplete_v2_history() {
    let (origin, prefix) = crate::tests::http::rustfs_bucket("v2-pages");
    let target = *origin.target_identity().unwrap();
    verify_history(100, Provider::native(&origin), target, prefix).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "large history qualification with 10,000 Avro lists"]
async fn large_v2_history_requires_every_page_and_a_fresh_inventory() {
    verify_history(10_000, Provider::default(), [3; 32], "v2-pages".into()).await;
}

async fn verify_history(snapshots: usize, provider: Provider, target: [u8; 32], prefix: String) {
    use crate::iceberg::{dependencies, metadata::TableMetadata};
    let provider = Arc::new(provider);
    let store = Store::new(provider.clone()).with_target_identity(target);
    let layout = crab_storage::StoreLayout::new(store.clone(), prefix);
    let repo = Uuid::now_v7();
    let request = serde_json::from_value(create("events")).unwrap();
    let mut table = TableMetadata::create(repo, Uuid::now_v7(), &request, 1).unwrap();
    let root = table.location.clone();
    let object = |location: &str| dependencies::key(repo, &layout, &root, location).unwrap();
    let data: Vec<_> = (0..513)
        .map(|i| format!("{root}/data/{i:04}.parquet"))
        .collect();
    let parquet = bytes::Bytes::from(parquet_rows(&[1]));
    for path in &data {
        store.put(&object(path), parquet.clone()).await.unwrap();
    }
    // Retain one unchanged manifest across many different manifest lists.
    let manifest = format!("{root}/metadata/files.avro");
    let files = manifest_bytes(
        &data
            .iter()
            .map(|p| (p.as_str(), 1, 0, parquet.len() as i64))
            .collect::<Vec<_>>(),
    );
    let list = bytes::Bytes::from(manifest_list(
        &[(&manifest, files.len() as i64, 0)],
        false,
        1,
        0,
    ));
    store.put(&object(&manifest), files.into()).await.unwrap();
    for i in 1..=snapshots {
        let path = format!("{root}/metadata/list-{i}.avro");
        store.put(&object(&path), list.clone()).await.unwrap();
        table.snapshots.push(serde_json::from_value(json!({
            "snapshot-id":i,"sequence-number":i,"timestamp-ms":i,"manifest-list":path,"summary":{"operation":"append"}
        })).unwrap());
    }
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("index");
    let verify = async |cached: bool| {
        dependencies::verify(repo, &layout, &table, cached.then_some(cache.as_path())).await
    };
    let requests = || (provider.take_requests(), provider.take_lists());
    let cold = ((snapshots + 1, 0), 1);
    let warm = ((0, snapshots + 1), 1);
    requests();
    verify(false).await.unwrap();
    assert_eq!(requests(), cold);
    verify(true).await.unwrap();
    assert_eq!(requests(), cold);
    let db = rusqlite::Connection::open(&cache).unwrap();
    for damage in [
        "UPDATE manifests SET payload=x'00'",
        "DELETE FROM manifests",
    ] {
        // Remove per-object projections so only a complete prefix can avoid GETs.
        db.execute(
            "DELETE FROM manifests WHERE json_type(CAST(payload AS TEXT),'$.version') IS NOT NULL",
            [],
        )
        .unwrap();
        verify(true).await.unwrap();
        assert_eq!(requests(), warm);
        let sql = format!(
            "{damage} WHERE id = (SELECT MIN(id) FROM manifests) AND id < (SELECT MAX(id) FROM manifests)"
        );
        assert_eq!(db.execute(&sql, []).unwrap(), 1);
        verify(true).await.unwrap();
        assert_eq!(requests(), cold);
    }
    store.delete(&object(&data[0])).await.unwrap();
    assert!(verify(true).await.is_err());
    assert_eq!(requests(), warm);
    assert!(verify(false).await.is_err());
    assert_eq!(requests(), cold);

    // Append a file that sorts before the retained page. A failed inventory
    // must not replace the root, and a retry should reuse the immutable page.
    let receipt = || {
        let payload: Vec<u8> = db.query_row(
            "SELECT payload FROM manifests WHERE json_type(CAST(payload AS TEXT),'$.pages') = 'array'",
            [], |row| row.get(0)).unwrap();
        serde_json::from_slice::<Value>(&payload).unwrap()
    };
    let before = receipt();
    assert!(!before["pages"].as_array().unwrap().is_empty());
    let early = format!("{root}/data/0000-first.parquet");
    let new_manifest = format!("{root}/metadata/first.avro");
    let new_list = format!("{root}/metadata/first-list.avro");
    let entries = manifest_bytes(&[(&early, 1, 0, parquet.len() as i64)]);
    let next = snapshots as i64 + 1;
    let list = manifest_list(&[(&new_manifest, entries.len() as i64, 0)], false, next, 0);
    store.put(&object(&early), parquet.clone()).await.unwrap();
    store
        .put(&object(&new_manifest), entries.into())
        .await
        .unwrap();
    store.put(&object(&new_list), list.into()).await.unwrap();
    table.snapshots.push(serde_json::from_value(json!({
        "snapshot-id":next,"sequence-number":next,"timestamp-ms":next,"manifest-list":new_list,"summary":{"operation":"append"}
    })).unwrap());
    assert!(
        dependencies::verify(repo, &layout, &table, Some(&cache))
            .await
            .is_err()
    );
    assert_eq!(receipt(), before);
    store.put(&object(&data[0]), parquet).await.unwrap();
    dependencies::verify(repo, &layout, &table, Some(&cache))
        .await
        .unwrap();
    let after = receipt();
    assert_eq!(after["count"], next);
    assert_eq!(after["pages"], before["pages"]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "large file inventory qualification"]
async fn v2_reference_limit_applies_across_manifests_with_or_without_cached_reads() {
    use crate::iceberg::{CatalogError, dependencies, metadata::TableMetadata};
    let provider = Arc::new(Provider::default());
    let store = Store::new(provider.clone()).with_target_identity([5; 32]);
    let layout = crab_storage::StoreLayout::new(store.clone(), "file-limit".into());
    let repo = Uuid::now_v7();
    let request = serde_json::from_value(create("events")).unwrap();
    let mut table = TableMetadata::create(repo, Uuid::now_v7(), &request, 1).unwrap();
    let root = table.location.clone();
    let object = |location: &str| dependencies::key(repo, &layout, &root, location).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("index");
    let parquet = bytes::Bytes::from(parquet_rows(&[1]));
    let mut previous = 0;
    for (sequence, count) in [(1, 100_000), (2, 100_001), (3, 131_072)] {
        let data: Vec<_> = (previous..count)
            .map(|i| format!("{root}/data/{i}.parquet"))
            .collect();
        for path in &data {
            store.put(&object(path), parquet.clone()).await.unwrap();
        }
        // Each Avro file must fit independently. Only the table-wide
        // reference limit should reject the last two histories.
        let mut manifests = Vec::new();
        for (n, chunk) in data.chunks(10_000).enumerate() {
            let path = format!("{root}/metadata/{sequence}-{n}.avro");
            let bytes = manifest_bytes(
                &chunk
                    .iter()
                    .map(|p| (p.as_str(), 1, 0, parquet.len() as i64))
                    .collect::<Vec<_>>(),
            );
            manifests.push((path, bytes.len() as i64));
            store
                .put(&object(&manifests[n].0), bytes.into())
                .await
                .unwrap();
        }
        let list = manifest_list(
            &manifests
                .iter()
                .map(|(p, n)| (p.as_str(), *n, 0))
                .collect::<Vec<_>>(),
            false,
            sequence,
            0,
        );
        let path = format!("{root}/metadata/list-{sequence}.avro");
        store.put(&object(&path), list.into()).await.unwrap();
        table.snapshots.push(
            serde_json::from_value(json!({
                "snapshot-id":sequence,"sequence-number":sequence,"timestamp-ms":sequence,
                "manifest-list":path,"summary":{"operation":"append"}
            }))
            .unwrap(),
        );
        for index in [None, Some(cache.as_path()), Some(cache.as_path())] {
            let result = dependencies::verify(repo, &layout, &table, index).await;
            if count == 100_000 {
                result.unwrap();
            } else {
                assert!(
                    matches!(result, Err(CatalogError::BadRequest(message)) if message.contains("Too many Iceberg file references"))
                );
            }
        }
        previous = count;
    }
}
