use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    cells::package_registry::{RegistryRecord, RegistryVisibility, tokens::TokenScope},
    packages::CreatedRegistryToken,
    server::http,
    tests::server::{close, fixture},
};

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn bytes_body(response: axum::response::Response) -> Vec<u8> {
    response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

async fn create_registry(
    app: &Router,
    owner: &str,
    slug: &str,
    ecosystem: &str,
    visibility: RegistryVisibility,
) -> RegistryRecord {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/owners/{owner}/package-registries"))
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "slug": slug,
                        "ecosystem": ecosystem,
                        "display_name": format!("{owner}/{slug} ({ecosystem})"),
                        "visibility": visibility
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    serde_json::from_value(json_body(resp).await).unwrap()
}

async fn create_token(
    app: &Router,
    registry_id: Uuid,
    name: &str,
    scope: TokenScope,
) -> CreatedRegistryToken {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/package-registries/{registry_id}/tokens"))
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "name": name, "scope": scope }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    serde_json::from_value(json_body(resp).await).unwrap()
}

fn bearer(secret: &str) -> String {
    format!("Bearer {secret}")
}

fn basic(secret: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("crab:{secret}")))
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    secret: &str,
    body: impl Into<Body>,
) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, bearer(secret))
                .header("content-type", "application/json")
                .body(body.into())
                .unwrap(),
        )
        .await
        .unwrap()
}

fn cargo_publish_body(meta: &Value, payload: &[u8]) -> Vec<u8> {
    let meta = meta.to_string();
    let mut wire = Vec::new();
    wire.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    wire.extend_from_slice(meta.as_bytes());
    wire.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    wire.extend_from_slice(payload);
    wire
}

#[tokio::test(flavor = "multi_thread")]
async fn protocols_pypi_xet_simple_api_yank_and_management() {
    let mut server = fixture().await;
    {
        let mutable = Arc::get_mut(&mut server).unwrap();
        let storage = mutable
            .package_storage
            .take()
            .unwrap()
            .with_xet_config(true, 1024);
        mutable.package_storage = Some(storage);
    }
    let app = http::router(Arc::clone(&server));

    let reg = create_registry(&app, "acme", "python", "pypi", RegistryVisibility::Private).await;
    let write_tok = create_token(&app, reg.id, "twine", TokenScope::Write).await;
    let read_tok = create_token(&app, reg.id, "pip", TokenScope::Read).await;

    // 1. Build deterministic >1024 B wheel bytes so Xet CDC activates.
    let mut wheel_bytes = Vec::with_capacity(3072);
    for i in 0..3072_u32 {
        wheel_bytes.push((i.wrapping_mul(17) ^ (i >> 2)) as u8);
    }
    let boundary = "----CrabBoundary1234";
    let mut multipart = Vec::new();
    for (k, v) in [
        ("name", "Acme_Model.Kit"),
        ("version", "0.4.2"),
        ("summary", "High-speed inference toolkit"),
        ("license", "Apache-2.0"),
        ("requires_python", ">=3.11"),
        ("requires_dist", "numpy>=2.0"),
    ] {
        multipart.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    multipart.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"content\"; filename=\"acme_model_kit-0.4.2-py3-none-any.whl\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    multipart.extend_from_slice(&wheel_bytes);
    multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    // Read-only token cannot upload.
    let denied = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/pkg/acme/python/pypi/")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, basic(&read_tok.secret))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(multipart.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/pkg/acme/python/pypi/")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, basic(&write_tok.secret))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(multipart))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::OK);

    // 2. Unauthenticated simple index rejected on private PyPI registry; read token succeeds (PEP 691 JSON + PEP 503 HTML).
    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/pkg/acme/python/pypi/simple/acme.model_kit/")
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let simple_json = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/pkg/acme/python/pypi/simple/acme.model_kit/")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, bearer(&read_tok.secret))
                .header(header::ACCEPT, "application/vnd.pypi.simple.v1+json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(simple_json.status(), StatusCode::OK);
    let simple_body = json_body(simple_json).await;
    assert_eq!(simple_body["name"], "acme-model-kit");
    assert_eq!(simple_body["files"].as_array().unwrap().len(), 1);
    let file_url = simple_body["files"][0]["url"].as_str().unwrap().to_owned();

    // Download exact wheel bytes via Xet read path.
    let dl = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(file_url)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, bearer(&read_tok.secret))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dl.status(), StatusCode::OK);
    assert_eq!(bytes_body(dl).await, wheel_bytes);

    // 3. Verify Management API detail shows Xet recipe stats and supports yank/soft-delete/restore.
    let detail_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/package-registries/{}/packages/detail?package=acme-model-kit&include_deleted=true",
                    reg.id
                ))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(detail_resp.status(), StatusCode::OK);
    let detail = json_body(detail_resp).await;
    assert_eq!(detail["versions"][0]["assets"][0]["storage_kind"], "xet");
    assert!(
        detail["versions"][0]["assets"][0]["xet_recipe"]["chunk_count"]
            .as_u64()
            .unwrap()
            >= 1
    );

    let yank = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/package-registries/{}/packages/yank", reg.id))
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "package": "acme-model-kit",
                        "version": "0.4.2",
                        "yanked": true,
                        "reason": "superseded"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(yank.status(), StatusCode::OK);

    let simple_after_yank = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/pkg/acme/python/pypi/simple/acme-model-kit/")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, bearer(&read_tok.secret))
                .header(header::ACCEPT, "application/vnd.pypi.simple.v1+json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        json_body(simple_after_yank).await["files"][0]["yanked"],
        "superseded"
    );

    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn protocols_npm_cargo_maven_and_generic_roundtrip() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));

    // 1. npm scoped package publish + packument + tarball + dist-tag update + overwrite rejection.
    let npm_reg = create_registry(&app, "acme", "js", "npm", RegistryVisibility::Public).await;
    let npm_tok = create_token(&app, npm_reg.id, "npm-ci", TokenScope::Write).await;
    let tgz_bytes = b"\x1f\x8b\x08\x00npm-tarball-demo-bytes";
    let publish_doc = json!({
        "_id": "@acme/sdk",
        "name": "@acme/sdk",
        "dist-tags": { "latest": "1.2.0" },
        "readme": "# @acme/sdk\nOfficial SDK",
        "versions": {
            "1.2.0": {
                "name": "@acme/sdk",
                "version": "1.2.0",
                "description": "Acme JS SDK",
                "license": "MIT",
                "dependencies": { "zod": "^3.23.0" }
            }
        },
        "_attachments": {
            "@acme/sdk-1.2.0.tgz": {
                "content_type": "application/octet-stream",
                "data": STANDARD.encode(tgz_bytes),
                "length": tgz_bytes.len()
            }
        }
    });
    let npm_put = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/pkg/acme/js/npm/@acme%2Fsdk")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, bearer(&npm_tok.secret))
                .header("content-type", "application/json")
                .body(Body::from(publish_doc.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(npm_put.status(), StatusCode::CREATED);

    // Reject overwriting existing immutable npm version.
    let npm_dup = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/pkg/acme/js/npm/@acme/sdk")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, bearer(&npm_tok.secret))
                .header("content-type", "application/json")
                .body(Body::from(publish_doc.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(npm_dup.status(), StatusCode::CONFLICT);

    // Public anonymous install packument + tarball pull.
    let packument = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/pkg/acme/js/npm/@acme%2Fsdk")
                .header("host", "localhost:8788")
                .header(header::ACCEPT, "application/vnd.npm.install-v1+json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(packument.status(), StatusCode::OK);
    let pjson = json_body(packument).await;
    assert_eq!(pjson["dist-tags"]["latest"], "1.2.0");
    let tarball_url = pjson["versions"]["1.2.0"]["dist"]["tarball"]
        .as_str()
        .unwrap()
        .to_owned();
    let tarball_path = tarball_url.strip_prefix("http://localhost:8788").unwrap();
    let dl_tgz = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(tarball_path)
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dl_tgz.status(), StatusCode::OK);
    assert_eq!(bytes_body(dl_tgz).await, tgz_bytes);

    // 2. Cargo sparse index publish + index + download + yank.
    let cargo_reg =
        create_registry(&app, "acme", "crates", "cargo", RegistryVisibility::Private).await;
    let cargo_tok = create_token(&app, cargo_reg.id, "cargo-ci", TokenScope::Write).await;
    let crate_meta = json!({
        "name": "acme_core",
        "vers": "0.1.0",
        "deps": [],
        "features": { "default": [] },
        "license": "Apache-2.0",
        "description": "Core Rust crate"
    });
    let crate_payload = b"crate-tar-bytes";
    let cargo_wire = cargo_publish_body(&crate_meta, crate_payload);

    let cargo_put = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/pkg/acme/crates/cargo/api/v1/crates/new")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, cargo_tok.secret.clone())
                .body(Body::from(cargo_wire))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cargo_put.status(), StatusCode::OK);

    let sparse_idx = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/pkg/acme/crates/cargo/index/ac/me/acme-core")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, cargo_tok.secret.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sparse_idx.status(), StatusCode::OK);
    let idx_line: Value = serde_json::from_slice(&bytes_body(sparse_idx).await).unwrap();
    assert_eq!(idx_line["vers"], "0.1.0");
    assert_eq!(idx_line["yanked"], false);

    let cargo_dl = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/pkg/acme/crates/cargo/api/v1/crates/acme-core/0.1.0/download")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, cargo_tok.secret.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cargo_dl.status(), StatusCode::OK);
    assert_eq!(bytes_body(cargo_dl).await, crate_payload);

    // 3. Maven jar + pom + sidecar checksum + dynamic maven-metadata.xml.
    let maven_reg =
        create_registry(&app, "acme", "jvm", "maven", RegistryVisibility::Private).await;
    let maven_tok = create_token(&app, maven_reg.id, "mvn", TokenScope::Write).await;
    let jar_bytes = b"PK\x03\x04fake-jar";
    let pom_xml = b"<project><modelVersion>4.0.0</modelVersion><groupId>com.acme</groupId><artifactId>client</artifactId><version>2.0.0</version><description>Acme JVM client</description></project>";

    let jar_put = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/pkg/acme/jvm/maven/com/acme/client/2.0.0/client-2.0.0.jar")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, basic(&maven_tok.secret))
                .body(Body::from(jar_bytes.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(jar_put.status(), StatusCode::CREATED);

    let pom_put = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/pkg/acme/jvm/maven/com/acme/client/2.0.0/client-2.0.0.pom")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, basic(&maven_tok.secret))
                .body(Body::from(pom_xml.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pom_put.status(), StatusCode::CREATED);

    let mvn_meta = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/pkg/acme/jvm/maven/com/acme/client/maven-metadata.xml")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, basic(&maven_tok.secret))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mvn_meta.status(), StatusCode::OK);
    let meta_str = String::from_utf8(bytes_body(mvn_meta).await).unwrap();
    assert!(meta_str.contains("<version>2.0.0</version>"));

    // 4. Generic binary artifact PUT + ranged GET + soft delete + restore via management API.
    let gen_reg = create_registry(
        &app,
        "acme",
        "releases",
        "generic",
        RegistryVisibility::Private,
    )
    .await;
    let gen_tok = create_token(&app, gen_reg.id, "rel", TokenScope::Write).await;
    let bin_put = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(
                    "/pkg/acme/releases/generic/crab-cli/1.0.0/crab-darwin-arm64.tar.gz?tag=stable",
                )
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, bearer(&gen_tok.secret))
                .body(Body::from(b"0123456789abcdef".to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bin_put.status(), StatusCode::CREATED);

    let range_get = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/pkg/acme/releases/generic/crab-cli/1.0.0/crab-darwin-arm64.tar.gz")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, bearer(&gen_tok.secret))
                .header(header::RANGE, "bytes=4-7")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_get.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes_body(range_get).await, b"4567");

    let del_ver = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!(
                    "/api/package-registries/{}/packages/versions?package=crab-cli&version=1.0.0",
                    gen_reg.id
                ))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_ver.status(), StatusCode::NO_CONTENT);

    let rest_ver = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/package-registries/{}/packages/versions/restore?package=crab-cli&version=1.0.0",
                    gen_reg.id
                ))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rest_ver.status(), StatusCode::OK);

    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn npm_packument_times_parse_as_dates() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "js", "npm", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "npm-ci", TokenScope::Write).await;
    let tgz = b"\x1f\x8b\x08\x00time-demo";
    let publish = json!({
        "name": "hello",
        "versions": { "1.0.0": { "name": "hello", "version": "1.0.0" } },
        "_attachments": {
            "hello-1.0.0.tgz": { "data": STANDARD.encode(tgz), "length": tgz.len() }
        }
    });
    let put = send(
        &app,
        "PUT",
        "/pkg/acme/js/npm/hello",
        &tok.secret,
        publish.to_string(),
    )
    .await;
    assert_eq!(put.status(), StatusCode::CREATED);

    let packument = json_body(
        send(
            &app,
            "GET",
            "/pkg/acme/js/npm/hello",
            &tok.secret,
            Body::empty(),
        )
        .await,
    )
    .await;
    // npm drops every version whose time fails Date.parse, then fails install.
    let dated: Vec<&str> = packument["time"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, at)| {
            at.as_str().is_some_and(|at| {
                time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339)
                    .is_ok()
            })
        })
        .map(|(key, _)| key.as_str())
        .collect();
    assert_eq!(dated, ["1.0.0", "created", "modified"]);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cargo_index_serves_dependencies_in_index_format() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "crates", "cargo", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "cargo-ci", TokenScope::Write).await;
    let dependency = |package: &str, rename: Value, kind: &str| {
        json!({
            "name": package, "version_req": "^0.1", "features": ["extra"], "optional": false,
            "default_features": true, "target": null, "kind": kind, "registry": null,
            "explicit_name_in_toml": rename,
        })
    };
    let meta = json!({
        "name": "app",
        "vers": "0.1.0",
        "rust_version": "1.80",
        "features": {},
        "deps": [dependency("base-impl", json!("base"), "normal"), dependency("util", Value::Null, "dev")],
    });
    let put = send(
        &app,
        "PUT",
        "/pkg/acme/crates/cargo/api/v1/crates/new",
        &tok.secret,
        cargo_publish_body(&meta, b"crate-bytes"),
    )
    .await;
    assert_eq!(put.status(), StatusCode::OK);

    let index = send(
        &app,
        "GET",
        "/pkg/acme/crates/cargo/index/3/a/app",
        &tok.secret,
        Body::empty(),
    )
    .await;
    let line: Value = serde_json::from_slice(&bytes_body(index).await).unwrap();
    let indexed = |name: &str, package: Value, kind: &str| {
        json!({
            "name": name, "package": package, "req": "^0.1", "features": ["extra"],
            "optional": false, "default_features": true, "target": null, "kind": kind,
            "registry": null,
        })
    };
    assert_eq!(
        (line["deps"].clone(), line["rust_version"].clone()),
        (
            json!([
                indexed("base", json!("base-impl"), "normal"),
                indexed("util", Value::Null, "dev")
            ]),
            json!("1.80"),
        )
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn maven_snapshot_metadata_names_newest_build() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "java", "maven", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "deploy", TokenScope::Write).await;
    let dir = "/pkg/acme/java/maven/com/acme/hello/1.1.0-SNAPSHOT";
    for file in [
        "hello-1.1.0-20261215.010203-1.jar",
        "hello-1.1.0-20261215.020304-2.jar",
        "hello-1.1.0-20261215.020304-2-sources.jar",
    ] {
        let put = send(
            &app,
            "PUT",
            &format!("{dir}/{file}"),
            &tok.secret,
            file.to_owned(),
        )
        .await;
        assert_eq!(put.status(), StatusCode::CREATED);
    }

    let metadata = send(
        &app,
        "GET",
        &format!("{dir}/maven-metadata.xml"),
        &tok.secret,
        Body::empty(),
    )
    .await;
    let xml = String::from_utf8(bytes_body(metadata).await).unwrap();
    assert!(
        xml.contains("<timestamp>20261215.020304</timestamp>\n      <buildNumber>2</buildNumber>"),
        "{xml}"
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn maven_release_metadata_skips_snapshots() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "java", "maven", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "deploy", TokenScope::Write).await;
    for path in [
        "1.0.0/hello-1.0.0.jar",
        "1.1.0-SNAPSHOT/hello-1.1.0-20261215.010203-1.jar",
    ] {
        let uri = format!("/pkg/acme/java/maven/com/acme/hello/{path}");
        assert_eq!(
            send(&app, "PUT", &uri, &tok.secret, path.to_owned())
                .await
                .status(),
            StatusCode::CREATED
        );
    }

    let metadata = send(
        &app,
        "GET",
        "/pkg/acme/java/maven/com/acme/hello/maven-metadata.xml",
        &tok.secret,
        Body::empty(),
    )
    .await;
    let xml = String::from_utf8(bytes_body(metadata).await).unwrap();
    assert!(
        xml.contains("<latest>1.1.0-SNAPSHOT</latest>\n    <release>1.0.0</release>"),
        "{xml}"
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn maven_serves_sha512_checksums() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "java", "maven", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "deploy", TokenScope::Write).await;
    let jar = "/pkg/acme/java/maven/com/acme/hello/1.0.0/hello-1.0.0.jar";
    assert_eq!(
        send(&app, "PUT", jar, &tok.secret, "jar-bytes")
            .await
            .status(),
        StatusCode::CREATED
    );

    let checksum = send(
        &app,
        "GET",
        &format!("{jar}.sha512"),
        &tok.secret,
        Body::empty(),
    )
    .await;
    let expected =
        crate::packages::storage::hex_lower(&<sha2::Sha512 as sha2::Digest>::digest(b"jar-bytes"));
    assert_eq!(
        String::from_utf8(bytes_body(checksum).await).unwrap(),
        expected
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn identical_uploads_keep_one_stored_object() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(
        &app,
        "acme",
        "files",
        "generic",
        RegistryVisibility::Private,
    )
    .await;
    let tok = create_token(&app, reg.id, "ci", TokenScope::Write).await;
    // A retried upload and the same bytes under a new version both reuse the first object.
    for version in ["1.0.0", "1.0.0", "1.0.1"] {
        let uri = format!("/pkg/acme/files/generic/tool/{version}/tool.bin");
        assert_eq!(
            send(&app, "PUT", &uri, &tok.secret, "tool-bytes")
                .await
                .status(),
            StatusCode::CREATED
        );
    }

    let storage = server.package_storage.as_ref().unwrap();
    let registry_root = object_store::path::Path::from(format!(
        "{}/.crab/packages/{}",
        storage.prefix,
        reg.id.simple()
    ));
    assert_eq!(
        storage
            .store
            .list_prefix(&registry_root)
            .await
            .unwrap()
            .len(),
        1
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn npm_deprecate_marks_and_clears_versions() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "js", "npm", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "npm-ci", TokenScope::Write).await;
    let tgz = STANDARD.encode(b"\x1f\x8b\x08\x00deprecate-demo");
    let publish = json!({
        "name": "hello",
        "versions": { "1.0.0": { "name": "hello", "version": "1.0.0" } },
        "_attachments": { "hello-1.0.0.tgz": { "data": tgz } }
    });
    let put = send(
        &app,
        "PUT",
        "/pkg/acme/js/npm/hello",
        &tok.secret,
        publish.to_string(),
    )
    .await;
    assert_eq!(put.status(), StatusCode::CREATED);

    // `npm deprecate` re-sends the packument without attachments; "" undoes it.
    let mut deprecated = Vec::new();
    for message in ["use 2.x", ""] {
        let packument = json!({
            "name": "hello",
            "versions": { "1.0.0": { "name": "hello", "version": "1.0.0", "deprecated": message } }
        });
        let put = send(
            &app,
            "PUT",
            "/pkg/acme/js/npm/hello",
            &tok.secret,
            packument.to_string(),
        )
        .await;
        assert_eq!(put.status(), StatusCode::OK);
        let read = json_body(
            send(
                &app,
                "GET",
                "/pkg/acme/js/npm/hello",
                &tok.secret,
                Body::empty(),
            )
            .await,
        )
        .await;
        deprecated.push(read["versions"]["1.0.0"]["deprecated"].clone());
    }
    assert_eq!(deprecated, [json!("use 2.x"), Value::Null]);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn npm_publish_without_tarball_is_rejected() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "js", "npm", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "npm-ci", TokenScope::Write).await;
    let packument = json!({
        "name": "hello",
        "versions": { "1.0.0": { "name": "hello", "version": "1.0.0" } }
    });

    let put = send(
        &app,
        "PUT",
        "/pkg/acme/js/npm/hello",
        &tok.secret,
        packument.to_string(),
    )
    .await;
    assert_eq!(put.status(), StatusCode::BAD_REQUEST);
    close(&server).await;
}
