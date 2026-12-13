use super::*;

#[test]
fn entity_tag_lists_use_weak_comparison_without_splitting_opaque_commas() {
    for (value, matches) in [
        ("\"current\"", true),
        ("W/\"current\"", true),
        ("*", true),
        ("\"old\", W/\"current\"", true),
        ("\"old,current\"", false),
        ("\"current\"garbage", false),
        ("\"unterminated", false),
        ("current", false),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(value).unwrap());
        assert_eq!(not_modified(&headers, "\"current\""), matches, "{value}");
    }
}

#[tokio::test]
async fn conditional_file_reads_authorize_before_not_modified() {
    use crate::tests::http::Harness;
    use crab_metadata::capsule_protocol::{
        Capsule, CapsuleGitPack, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind,
        CapsuleTransaction, CapsuleVisibilityDelta,
    };

    fn visible_capsule(
        transaction: &CapsuleTransaction,
        packs: Vec<CapsuleGitPack>,
        objects: Vec<String>,
    ) -> Capsule {
        // Native Git's packed closure supplies complete replacement evidence
        // so the real checkpoint can validate this fixture's visibility.
        let edits = transaction
            .edits()
            .iter()
            .map(|edit| {
                (
                    edit.ref_name().to_owned(),
                    crab_metadata::git_visibility::GitVisibilityEdit::from_replacement_objects(
                        edit.expected_old().map(str::to_owned),
                        edit.new_oid().unwrap().to_owned(),
                        objects.clone(),
                    ),
                )
            })
            .collect();
        let visibility = CapsuleVisibilityDelta::new(edits).unwrap();
        Capsule::build(
            transaction,
            packs,
            vec![CapsuleSection::new(
                CapsuleSectionKind::VisibilityDelta,
                visibility.encode().unwrap(),
            )],
        )
        .unwrap()
    }

    let h = Harness::new(false).await;
    let alice = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let repository = h.server.repositories.values()[0].clone();
    let history = crate::tests::git::history_with_entries(&[
        ("asset", 0o100644, b"same bytes\n"),
        ("executable", 0o100755, b"same bytes\n"),
    ]);
    let commit = history.oids[0].clone();
    let original_objects = history.object_ids.clone();
    let root = crab_write::capsule_protocol::open_root(&repository.layout)
        .await
        .unwrap();
    let transaction = CapsuleTransaction::new(
        root.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(commit.clone()),
            None,
        )],
    )
    .unwrap();
    let capsule = visible_capsule(&transaction, vec![history.pack], history.object_ids);
    crab_write::capsule_protocol::publish(&repository.layout, root, &transaction, capsule)
        .await
        .unwrap();
    let url = format!(
        "{}/api/repos/team/private/file-preview?path=asset",
        h.origin
    );
    let response = h
        .http
        .get(&url)
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let original = response.headers()[header::ETAG].clone();
    let value: serde_json::Value = response.json().await.unwrap();
    assert_eq!(value["preview"]["text"], "same bytes\n");
    let response = h
        .http
        .get(&url)
        .header(header::COOKIE, &bob)
        .header(header::IF_NONE_MATCH, &original)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    let response = h
        .http
        .get(url.replace("path=asset", "path=executable"))
        .header(header::COOKIE, &bob)
        .header(header::IF_NONE_MATCH, &original)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_ne!(response.headers()[header::ETAG], original);
    let response = h
        .http
        .get(url.replace("path=asset", "path=missing"))
        .header(header::COOKIE, &bob)
        .header(header::IF_NONE_MATCH, "*")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = h
        .http
        .get(&url)
        .header(header::COOKIE, &bob)
        .header(header::IF_NONE_MATCH, "\"tampered\"")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // A changed commit must invalidate JSON even when this path's bytes
    // are unchanged, including within the normal browse probe interval.
    let changed = crate::tests::git::history_with_blob(b"same bytes\n");
    let root = crab_write::capsule_protocol::open_root(&repository.layout)
        .await
        .unwrap();
    let transaction = CapsuleTransaction::new(
        root.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            Some(commit.clone()),
            Some(changed.oids[0].clone()),
            None,
        )],
    )
    .unwrap();
    let capsule = visible_capsule(&transaction, vec![changed.pack], changed.object_ids);
    crab_write::capsule_protocol::publish(&repository.layout, root, &transaction, capsule)
        .await
        .unwrap();
    let response = h
        .http
        .get(&url)
        .header(header::COOKIE, &bob)
        .header(header::IF_NONE_MATCH, &original)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let current_tag = response.headers()[header::ETAG].clone();
    let current: serde_json::Value = response.json().await.unwrap();
    assert_ne!(current["commit"], value["commit"]);
    assert_eq!(current["oid"], value["oid"]);
    let response = h
        .http
        .get(url.replace("path=asset", "path=executable"))
        .header(header::COOKIE, &bob)
        .header(header::IF_NONE_MATCH, "*")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // Ref publication alone does not increment root generation. A real
    // ref checkpoint advances it while preserving the selected commit.
    let root = crab_write::capsule_protocol::open_root(&repository.layout)
        .await
        .unwrap();
    let transaction = CapsuleTransaction::new(
        root.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/other",
            None,
            Some(commit),
            None,
        )],
    )
    .unwrap();
    let capsule = visible_capsule(&transaction, Vec::new(), original_objects);
    crab_write::capsule_protocol::publish(&repository.layout, root, &transaction, capsule)
        .await
        .unwrap();
    crab_remote::checkpoint::publish_capsule_checkpoint(
        &repository.layout,
        1,
        16 * 1024 * 1024,
        &h.server.cancellation,
    )
    .await
    .unwrap();
    let response = h
        .http
        .get(&url)
        .header(header::COOKIE, &bob)
        .header(header::IF_NONE_MATCH, &current_tag)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let advanced = response.headers()[header::ETAG].clone();
    assert_ne!(advanced, current_tag);
    let next: serde_json::Value = response.json().await.unwrap();
    assert_eq!(next["commit"], current["commit"]);
    assert_ne!(next["generation"], current["generation"]);
    let members = repository
        .config
        .members
        .iter()
        .filter(|member| member.subject != "bob-id")
        .cloned()
        .collect();
    let catalog = h.server.catalog().unwrap();
    catalog
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    let response = h
        .http
        .get(&url)
        .header(header::COOKIE, &bob)
        .header(header::IF_NONE_MATCH, &advanced)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let response = h
        .http
        .get(&url)
        .header(header::IF_NONE_MATCH, "*")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // The old materialized route must not authorize a reused catalog name.
    let (mut document, etag) = catalog.load().await.unwrap();
    document.repositories[0].id = uuid::Uuid::now_v7();
    document.version += 1;
    let root = catalog.root();
    root.store
        .update(
            &root.path(".crab/http-server/v1/catalog.json"),
            serde_json::to_vec(&document).unwrap().into(),
            etag.unwrap(),
        )
        .await
        .unwrap();
    let response = h
        .http
        .get(&url)
        .header(header::COOKIE, &alice)
        .header(header::IF_NONE_MATCH, "*")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    h.close().await;
}
