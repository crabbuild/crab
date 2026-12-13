use super::*;

#[tokio::test]
async fn inspection_matches_only_listed_tokens_and_retains_actual_get_identity() {
    for (case, accepted, name) in [
        (1, true, "LIST omits GET version"),
        (2, false, "provided LIST version mismatches"),
        (4, false, "null version without ETag"),
        (5, false, "null version with weak ETag"),
        (6, true, "null version with strong ETag"),
        (
            8,
            true,
            "GET immutable version enriches omitted LIST identity",
        ),
        (9, false, "provided LIST ETag mismatches"),
    ] {
        let (backend, store) = store();
        store
            .put(&Path::from("repo/locks/clock"), Bytes::new().into())
            .await
            .unwrap();
        backend.identity_case.store(case, Ordering::SeqCst);
        let before = backend.writes.load(Ordering::SeqCst);
        let result = inspect_domain(&store, "repo", None).await.unwrap();
        if accepted {
            assert!(
                matches!(result, DomainInspection::Stable { .. }),
                "{name}: {result:?}"
            );
            let captured = capture(&store, "repo").await.unwrap().unwrap();
            assert_eq!(
                captured.identities["locks/clock"].version.as_deref(),
                Some(if case == 6 { "null" } else { "body-version" })
            );
            assert_eq!(captured.identities["locks/clock"].etag.is_some(), case != 8);
        } else {
            assert_eq!(result, DomainInspection::Unsupported, "{name}");
        }
        assert_eq!(backend.writes.load(Ordering::SeqCst), before);
        assert!(backend.get_count.load(Ordering::SeqCst) > 0);
    }
}

#[tokio::test]
async fn inspection_detects_get_version_drift_even_when_list_omits_version() {
    let (backend, store) = store();
    store
        .put(&Path::from("repo/locks/clock"), Bytes::new().into())
        .await
        .unwrap();
    backend.identity_case.store(3, Ordering::SeqCst);
    let before = backend.writes.load(Ordering::SeqCst);
    assert_eq!(
        inspect_domain(&store, "repo", None).await.unwrap(),
        DomainInspection::Unsupported
    );
    assert_eq!(backend.writes.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn inspection_bounds_extra_get_identity_before_polling_the_body() {
    let (backend, store) = store();
    store
        .put(&Path::from("repo/locks/clock"), Bytes::new().into())
        .await
        .unwrap();
    backend.identity_case.store(7, Ordering::SeqCst);
    let before = backend.writes.load(Ordering::SeqCst);
    assert_eq!(
        inspect_domain(&store, "repo", None).await.unwrap(),
        DomainInspection::Unsupported
    );
    assert!(!backend.body_polled.load(Ordering::SeqCst));
    assert_eq!(backend.writes.load(Ordering::SeqCst), before);
}
