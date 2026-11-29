use std::{
    io::{Read, Write},
    path::Path,
    time::{Duration, Instant},
};

use axum::http::{StatusCode, header};
use crab_remote::prepare::{HydratedSource, NativeSource, prepare_native_content};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::tests::{
    git,
    http::{Harness, browser::Browser, rustfs_store},
    xet::publish_history,
};

const SIZE: u64 = 2 * 1024 * 1024 * 1024 + 12_345;
const BUDGET: Duration = Duration::from_secs(30 * 60);

fn source_file(path: &Path) -> ([u8; 32], [u8; 32]) {
    let mut output = std::fs::File::create(path).unwrap();
    let mut sha = Sha256::new();
    let mut blake = blake3::Hasher::new();
    let mut block = vec![0; 1024 * 1024];
    let mut remaining = SIZE;
    let mut index = 0_u64;
    while remaining > 0 {
        // Distinct deterministic blocks exercise real storage and reconstruction,
        // rather than a sparse file or one repeating deduplicated chunk.
        let count = remaining.min(block.len() as u64) as usize;
        blake3::Hasher::new()
            .update(&index.to_le_bytes())
            .finalize_xof()
            .fill(&mut block[..count]);
        output.write_all(&block[..count]).unwrap();
        sha.update(&block[..count]);
        blake.update(&block[..count]);
        remaining -= count as u64;
        index += 1;
    }
    (sha.finalize().into(), *blake.finalize().as_bytes())
}

fn digest(path: &Path) -> [u8; 32] {
    let mut input = std::fs::File::open(path).unwrap();
    let mut sha = Sha256::new();
    let mut block = vec![0; 1024 * 1024];
    loop {
        let count = input.read(&mut block).unwrap();
        if count == 0 {
            return sha.finalize().into();
        }
        sha.update(&block[..count]);
    }
}

// Preparation owns its private layout. Discover the actual xorb files and
// bind them to the returned catalog before publishing this fixture's pointers.
fn xorb_paths(root: &Path) -> std::collections::BTreeMap<String, std::path::PathBuf> {
    let mut pending = vec![root.to_owned()];
    let mut paths = std::collections::BTreeMap::new();
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            } else if entry
                .path()
                .extension()
                .is_some_and(|value| value == "xorb")
            {
                paths.insert(
                    entry
                        .path()
                        .file_stem()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned(),
                    entry.path(),
                );
            }
        }
    }
    paths
}

async fn resume(h: &Harness, url: &str, cookie: &str, etag: &str, path: &Path) {
    let mut output = tokio::fs::File::create(path).await.unwrap();
    let split = 1024 * 1024 + 17;
    for (start, end) in [(0, split - 1), (split, SIZE - 1)] {
        let mut response = h
            .http
            .get(url)
            .header(header::COOKIE, cookie)
            .header(header::RANGE, format!("bytes={start}-{end}"))
            .header(header::IF_RANGE, etag)
            .timeout(BUDGET)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            response.headers()[header::CONTENT_RANGE],
            format!("bytes {start}-{end}/{SIZE}")
        );
        while let Some(chunk) = response.chunk().await.unwrap() {
            output.write_all(&chunk).await.unwrap();
        }
    }
    output.flush().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "2 GiB per format; requires agent-browser, built UI, local RustFS, and external CARGO_TARGET_DIR"]
async fn browser_downloads_large_lfs_and_xet_without_cdn() {
    let target = std::path::PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").unwrap());
    assert!(target.is_absolute() && target.is_dir());
    let workspace = tempfile::Builder::new()
        .prefix("browser-origin-")
        .tempdir_in(&target)
        .unwrap();
    let root = workspace.path();
    // Auth flows and repository publication require conditional writes, which
    // LocalFileSystem does not implement. Use the same local S3 fixture as the
    // corpus qualifications, with its payload data on the workspace volume.
    let store = rustfs_store("browser-origin-downloads");
    let h = Harness::new_with_store(false, false, store).await;
    h.initialize_directory().await;
    assert!(h.server.download_url.is_none());
    let cookie = h.login().await;
    let source = root.join("source.bin");
    eprintln!("Generating {SIZE} nonrepeating bytes");
    let source_path = source.clone();
    let (sha, blake) = tokio::task::spawn_blocking(move || source_file(&source_path))
        .await
        .unwrap();
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    eprintln!("Publishing LFS through the verified streaming store");
    crab_lfs::LfsObjectStore::new(repository.store.clone(), &repository.config.prefix)
        .put_stream_with_size(&sha, Some(SIZE), &source)
        .await
        .unwrap();
    eprintln!("Preparing native multi-xorb Xet content");
    let staging = root.join("prepared");
    std::fs::create_dir(&staging).unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let (content, pointers) = prepare_native_content(
        &[NativeSource::Hydrated(HydratedSource {
            path: source,
            descriptor: None,
            size: SIZE,
            expected_hash: Some(blake),
        })],
        &staging,
        SIZE * 2,
        &cancel,
    )
    .await
    .unwrap();
    assert!(content.xorbs().len() > 1);
    let paths = xorb_paths(&staging);
    let catalog = content.pointer_catalog();
    for (hash, xorb) in catalog.xorbs() {
        let bytes = tokio::fs::read(&paths[hash]).await.unwrap();
        assert_eq!(bytes.len() as u64, xorb.encoded_size());
        assert_eq!(blake3::hash(&bytes).to_hex().as_str(), xorb.body_digest());
        repository
            .layout
            .store()
            .put(&repository.layout.xorb_path(hash), bytes.into())
            .await
            .unwrap();
    }
    for (index, artifact) in content.shards().iter().enumerate() {
        let bytes = tokio::fs::read(staging.join(format!("native-shard-{index}")))
            .await
            .unwrap();
        assert_eq!(blake3::hash(&bytes).as_bytes(), artifact.body_hash());
        assert_eq!(content.shards().len(), 1);
        let hash = catalog.shards().keys().next().unwrap();
        repository
            .layout
            .store()
            .put(&repository.layout.shard_path(hash), bytes.into())
            .await
            .unwrap();
    }
    let lfs = crab_git::LfsPointer {
        oid: sha,
        size: SIZE,
        extensions: vec![],
    }
    .serialize();
    let history = git::history_with_entries(&[
        ("model-lfs.bin", 0o100644, &lfs),
        ("model-xet.bin", 0o100644, &pointers[0]),
    ]);
    let commit = publish_history(
        &repository.layout,
        "refs/heads/main",
        history,
        catalog.clone(),
    )
    .await;
    eprintln!(
        "Published {} xorbs; opening the real repository directory",
        content.xorbs().len()
    );
    let downloads = root.join("downloads");
    std::fs::create_dir(&downloads).unwrap();
    let browser = Browser::new("large-origin-downloads");
    browser
        .run(&[
            "--download-path",
            downloads.to_str().unwrap(),
            "open",
            &format!("{}/team/private", h.origin),
        ])
        .await;
    browser.sign_in().await;
    browser
        .run(&["wait", "a[aria-label='Download model-xet.bin']"])
        .await;
    browser
        .run(&[
            "screenshot",
            target
                .join("browser-origin-downloads.png")
                .to_str()
                .unwrap(),
        ])
        .await;
    let mut results = Vec::new();
    for (name, route, classification) in [
        ("model-lfs.bin", "lfs-content", "LfsPointer"),
        ("model-xet.bin", "crab-content", "CrabPointer"),
    ] {
        let path_hex = name
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let relative = format!(
            "/api/repos/team/private/{route}?rev={commit}&path_hex={path_hex}&download=true"
        );
        let url = format!("{}{relative}", h.origin);
        let selector = format!("a[aria-label='Download {name}']");
        browser.run(&["wait", &selector]).await;
        let row = format!("tr:has({selector}) .directory-size");
        let metadata = browser.run(&["get", "text", &row]).await;
        assert!(metadata.contains(if classification == "LfsPointer" {
            "LFS"
        } else {
            "Crab / Xet"
        }));
        assert!(metadata.contains("2 GB"));
        assert_eq!(
            browser
                .run(&["get", "attr", &selector, "href"])
                .await
                .trim(),
            relative
        );
        let head = h
            .http
            .head(&url)
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert!(!head.headers().contains_key(header::LOCATION));
        assert_eq!(head.headers()[header::CONTENT_LENGTH], SIZE.to_string());
        assert_eq!(head.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(
            head.headers()[header::CONTENT_DISPOSITION],
            format!("attachment; filename*=UTF-8''{name}")
        );
        let etag = head.headers()[header::ETAG].to_str().unwrap().to_owned();
        let destination = downloads.join(name);
        let started = Instant::now();
        eprintln!("Clicking directory download: {name}");
        browser.run(&["click", &selector]).await;
        let partial = downloads.join(format!("{name}.crdownload"));
        tokio::time::timeout(BUDGET, async {
            // Chrome can reserve the final filename before its partial file
            // is finalized. Existence alone does not prove a completed save;
            // wait for all bytes, then independently verify their digest.
            while !std::fs::metadata(&destination).is_ok_and(|file| file.len() == SIZE)
                || partial.exists()
            {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(std::fs::metadata(&destination).unwrap().len(), SIZE);
        let saved = destination.clone();
        assert_eq!(
            tokio::task::spawn_blocking(move || digest(&saved))
                .await
                .unwrap(),
            sha
        );
        let browser_seconds = started.elapsed().as_secs_f64();
        eprintln!("Browser saved {name}: {SIZE} bytes, SHA-256 matches, {browser_seconds:.2}s");
        std::fs::remove_file(destination).unwrap();
        let resumed = root.join("resumed.bin");
        resume(&h, &url, &cookie, &etag, &resumed).await;
        let saved = resumed.clone();
        assert_eq!(
            tokio::task::spawn_blocking(move || digest(&saved))
                .await
                .unwrap(),
            sha
        );
        std::fs::remove_file(resumed).unwrap();
        assert_eq!(
            h.http
                .get(&url)
                .header(header::COOKIE, &cookie)
                .header(header::RANGE, format!("bytes={SIZE}-"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::RANGE_NOT_SATISFIABLE
        );
        assert_eq!(
            h.http.get(&url).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        results.push(json!({
            "file":name,"classification":classification,"bytes":SIZE,
            "sha256":sha.iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
            "browser_seconds":browser_seconds,"resumed_sha256_matches":true,
        }));
        eprintln!("Resume and authorization checks passed: {name}");
    }
    drop(browser);
    h.close().await;
    let report = target.join("browser-origin-downloads.json");
    std::fs::write(
        &report,
        serde_json::to_vec_pretty(&json!({"cdn":false,"commit":commit,"results":results})).unwrap(),
    )
    .unwrap();
    eprintln!("Proof: {}", report.display());
}
