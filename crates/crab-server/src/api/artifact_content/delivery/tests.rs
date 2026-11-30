use super::*;
use crate::tests::{
    git,
    http::Harness,
    xet::{SOURCE_FILE, publish_history},
};
use crab_metadata::capsule_protocol::PointerCatalog;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

#[test]
fn tickets_are_encrypted_expiring_and_bound_to_the_exact_resource_and_deployment() {
    let key = [42; 32];
    let ticket = Ticket {
        kind: Kind::Lfs,
        session: Some([7; 32]),
        expires: 600,
        etag: "\"hash\"".into(),
        size: 42,
    };
    let token = seal(&key, "https://downloads.example/resource", &ticket).unwrap();
    for (key, audience, now, accepted) in [
        (key, "https://downloads.example/resource", 1, true),
        (key, "https://downloads.example/other", 1, false),
        (key, "https://other.example/resource", 1, false),
        (key, "https://downloads.example/resource", 600, false),
        ([9; 32], "https://downloads.example/resource", 1, false),
    ] {
        assert_eq!(open(&key, audience, &token, now).is_some(), accepted);
    }
    let mut damaged = URL_SAFE_NO_PAD.decode(token).unwrap();
    *damaged.last_mut().unwrap() ^= 1;
    assert!(
        open(
            &key,
            "https://downloads.example/resource",
            &URL_SAFE_NO_PAD.encode(damaged),
            1
        )
        .is_none()
    );
}

#[test]
fn download_filename_encodes_unicode_and_header_delimiters() {
    let path = GitPath::new("dir/model é\r\n.bin".as_bytes().to_vec()).unwrap();
    assert_eq!(
        disposition(&path).unwrap(),
        "attachment; filename*=UTF-8''model%20%C3%A9%0D%0A.bin"
    );
}

const LFS_BODY: &[u8] = b"LFS browser download payload";

#[tokio::test(flavor = "multi_thread")]
async fn admission_probes_share_both_readers_range_policy_without_reading_payloads() {
    let h = Harness::with_downloads(url::Url::parse("https://downloads.example").unwrap()).await;
    let cookie = h.login().await;
    let commit = publish_files(&h).await;
    for (name, route, size) in [
        ("model.lfs", "lfs-content", LFS_BODY.len()),
        ("model.xet", "crab-content", SOURCE_FILE.content.len()),
    ] {
        let path = super::super::super::encode_hex(name.as_bytes());
        let action = format!(
            "{}/api/repos/team/private/{route}?rev={commit}&path_hex={path}&download=true",
            h.origin
        );
        let issued = h
            .http
            .get(action)
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        let viewer = url::Url::parse(issued.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let origin = format!("{}{}?{}", h.origin, viewer.path(), viewer.query().unwrap());
        let outside = format!("bytes={size}-");
        for (range, validator, probe, status, selected) in [
            ("bytes=0-2", None, true, StatusCode::OK, Some("bytes=0-2")),
            ("Bytes=+0-+2", None, true, StatusCode::OK, Some("bytes=0-2")),
            (
                outside.as_str(),
                None,
                true,
                StatusCode::RANGE_NOT_SATISFIABLE,
                None,
            ),
            (
                "bytes=2-1",
                None,
                true,
                StatusCode::RANGE_NOT_SATISFIABLE,
                None,
            ),
            (
                "bytes=-0",
                None,
                true,
                StatusCode::RANGE_NOT_SATISFIABLE,
                None,
            ),
            (
                "bytes=18446744073709551616-",
                None,
                true,
                StatusCode::RANGE_NOT_SATISFIABLE,
                None,
            ),
            (
                "bytes=broken",
                None,
                true,
                StatusCode::RANGE_NOT_SATISFIABLE,
                None,
            ),
            ("items=0-2", None, true, StatusCode::OK, Some("full")),
            ("bytes=0-2,4-6", None, true, StatusCode::OK, Some("full")),
            (
                "bytes=broken",
                Some("\"other\""),
                true,
                StatusCode::OK,
                Some("full"),
            ),
            ("bytes=broken", None, false, StatusCode::OK, None),
        ] {
            let mut request = h.http.head(&origin).header(header::RANGE, range);
            if probe {
                request = request.header("x-crab-download-probe", "1");
            }
            if let Some(validator) = validator {
                request = request.header(header::IF_RANGE, validator);
            }
            let response = request
                .send()
                .await
                .unwrap_or_else(|error| panic!("Probe failed: {}", error.without_url()));
            let actual = response
                .headers()
                .get("x-crab-download-range")
                .map(|value| value.to_str().unwrap());
            assert_eq!(
                (response.status(), actual),
                (status, selected),
                "{name} {range}"
            );
        }
    }
    assert_eq!(
        h.download_requests[1].load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    h.close().await;
}

async fn publish_files(h: &Harness) -> String {
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let bytes = LFS_BODY;
    let oid = Sha256::digest(bytes).into();
    crab_lfs::LfsObjectStore::new(repository.store.clone(), &repository.config.prefix)
        .put(&oid, bytes::Bytes::copy_from_slice(bytes))
        .await
        .unwrap();
    let lfs = crab_git::LfsPointer {
        oid,
        size: bytes.len() as u64,
        extensions: vec![],
    }
    .serialize();
    let mut catalog = PointerCatalog::new();
    SOURCE_FILE.stage(&repository.layout, &mut catalog).await;
    let crab = SOURCE_FILE.pointer(SOURCE_FILE.content.len(), SOURCE_FILE.shard_hash);
    let history = git::history_with_entries(&[
        ("model.lfs", 0o100644, &lfs),
        ("model.xet", 0o100644, crab.as_bytes()),
        ("README.txt", 0o100644, b"ordinary git"),
    ]);
    publish_history(&repository.layout, "refs/heads/main", history, catalog).await
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_delivery_reuses_both_readers_and_rechecks_the_issuing_session() {
    let h = Harness::with_downloads(url::Url::parse("https://downloads.example").unwrap()).await;
    let alice = h.login().await;
    let commit = publish_files(&h).await;
    let bytes = LFS_BODY;
    let tree = h
        .json(
            &format!("/api/repos/team/private/tree?rev={commit}"),
            &alice,
        )
        .await;
    let metadata = tree["items"].as_array().unwrap();
    for (name, classification, size) in [
        ("model.lfs", "LfsPointer", bytes.len()),
        ("model.xet", "CrabPointer", SOURCE_FILE.content.len()),
        ("README.txt", "OrdinaryGit", 12),
    ] {
        let row = metadata.iter().find(|row| row["path"] == name).unwrap();
        assert_eq!(
            (&row["classification"], &row["size"]),
            (&Value::from(classification), &Value::from(size))
        );
    }
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut issued = Vec::new();
    let mut actions = Vec::new();
    for (name, route, expected) in [
        ("model.lfs", "lfs-content", bytes),
        ("model.xet", "crab-content", SOURCE_FILE.content),
    ] {
        let path = super::super::super::encode_hex(name.as_bytes());
        let url = format!(
            "{}/api/repos/team/private/{route}?rev={commit}&path_hex={path}&download=true",
            h.origin
        );
        let response = http
            .get(&url)
            .header(header::COOKIE, &alice)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        let viewer =
            url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        assert_eq!(viewer.host_str(), Some("downloads.example"));
        let origin = format!("{}{}?{}", h.origin, viewer.path(), viewer.query().unwrap());
        // The edge has no browser cookie; the encrypted ticket selects its
        // issuing session and the origin checks current repository membership.
        let head = http.head(&origin).send().await.unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        let etag = head.headers()[header::ETAG].clone();
        assert_eq!(head.headers()["x-crab-download-authorized"], "1");
        let response = http
            .get(&origin)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(response.bytes().await.unwrap(), expected);
        let response = http
            .get(&origin)
            .header(header::RANGE, "bytes=2-6")
            .header(header::IF_RANGE, &etag)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.bytes().await.unwrap(), &expected[2..7]);
        let response = http
            .get(&origin)
            .header(header::RANGE, "bytes=99999-")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        let response = http
            .get(origin.replace(&commit, &"0".repeat(40)))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        issued.push(origin);
        actions.push(url);
    }
    let permit = Arc::clone(&h.server.transfer_admission.local)
        .acquire_many_owned(4)
        .await
        .unwrap();
    // Warm-cache authorization does not compete with cold payload transfers.
    assert_eq!(
        http.head(&issued[0]).send().await.unwrap().status(),
        StatusCode::OK
    );
    for action in &actions {
        assert_eq!(
            http.get(action)
                .header(header::COOKIE, &alice)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::TEMPORARY_REDIRECT
        );
    }
    drop(permit);

    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let mut bob_tickets = Vec::new();
    for (action, alice_ticket) in actions.iter().zip(&issued) {
        let response = http
            .get(action)
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        let url = url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        assert_eq!(url.path(), url::Url::parse(alice_ticket).unwrap().path());
        bob_tickets.push(format!(
            "{}{}?{}",
            h.origin,
            url.path(),
            url.query().unwrap()
        ));
    }
    let alice_account = h.json("/api/session", &alice).await["account"].clone();
    let members = h.json("/api/repos/team/private/members", &alice).await;
    let alice_member = members["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["account"] == alice_account)
        .unwrap();
    h.write(reqwest::Method::PUT, "/api/repos/team/private/members", &alice,
        serde_json::json!({"expected_revision": members["revision"], "members": [alice_member], "groups": members["groups"]}))
        .await.error_for_status().unwrap();
    for url in bob_tickets {
        assert_eq!(
            http.head(url).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
    h.write(
        reqwest::Method::POST,
        "/auth/logout",
        &alice,
        serde_json::json!({}),
    )
    .await
    .error_for_status()
    .unwrap();
    for url in issued {
        assert_eq!(
            http.head(url).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser, Node.js, and the built embedded UI"]
async fn browser_downloads_both_readers_through_an_authorized_warm_edge() {
    use crate::tests::http::browser::Browser;
    use tokio::io::{AsyncBufReadExt as _, BufReader};
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);
    let viewer = url::Url::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let h = Harness::with_downloads(viewer.clone()).await;
    let commit = publish_files(&h).await;
    let cookie = h.login().await;
    let mut edge = tokio::process::Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/tests/download_edge.mjs"
        ))
        .arg(&h.origin)
        .arg(port.to_string())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(edge.stdout.take().unwrap()).lines();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(10), stdout.next_line())
            .await
            .unwrap()
            .unwrap()
            .as_deref(),
        Some("ready")
    );
    let browser = Browser::new("cdn-content");
    browser
        .run(&[
            "open",
            &format!("{}/team/private/blob/main/model.lfs", h.origin),
        ])
        .await;
    browser.sign_in().await;
    let output = tempfile::tempdir().unwrap();
    for (name, label, expected) in [
        ("model.lfs", "Download Git LFS file", LFS_BODY),
        ("model.xet", "Download Crab file", SOURCE_FILE.content),
    ] {
        browser
            .run(&[
                "open",
                &format!("{}/team/private/blob/main/{name}", h.origin),
            ])
            .await;
        let selector = format!("a[aria-label='{label}']");
        browser.run(&["wait", &selector]).await;
        for attempt in 0..2 {
            let destination = output.path().join(format!("{attempt}-{name}"));
            browser
                .run(&["download", &selector, destination.to_str().unwrap()])
                .await;
            assert_eq!(std::fs::read(destination).unwrap(), expected);
        }
    }
    let stats: Value = h
        .http
        .get(viewer.join("stats").unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        (stats["bodies"].as_u64(), stats["checks"].as_u64()),
        (Some(2), Some(4))
    );
    for (name, route, size) in [
        ("model.lfs", "lfs-content", LFS_BODY.len()),
        ("model.xet", "crab-content", SOURCE_FILE.content.len()),
    ] {
        let path = super::super::super::encode_hex(name.as_bytes());
        let action = format!(
            "{}/api/repos/team/private/{route}?rev={commit}&path_hex={path}&download=true",
            h.origin
        );
        let issued = h
            .http
            .get(action)
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        let location = issued.headers()[header::LOCATION].to_str().unwrap();
        let denied = h
            .http
            .get(location)
            .header(header::RANGE, format!("bytes={size}-"))
            .send()
            .await
            .unwrap_or_else(|error| panic!("Edge transfer failed: {}", error.without_url()));
        assert_eq!(denied.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            denied.headers()[header::CONTENT_RANGE],
            format!("bytes */{size}")
        );
    }
    assert_eq!(
        h.download_requests[1].load(std::sync::atomic::Ordering::SeqCst),
        2
    );
    drop(browser);
    edge.kill().await.unwrap();
    edge.wait().await.unwrap();
    h.close().await;
}
