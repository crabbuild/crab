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

async fn get(app: &Router, uri: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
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
                    "/api/package-registries/{}/packages/detail?package=acme-model-kit",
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
    assert_eq!(detail["files"]["files"][0]["storage_kind"], "xet");
    let browser_path = detail["files"]["files"][0]["browser_download_path"]
        .as_str()
        .unwrap();
    assert_eq!(bytes_body(get(&app, browser_path).await).await, wheel_bytes);
    assert!(
        detail["files"]["files"][0]["xet_recipe"]["chunk_count"]
            .as_u64()
            .unwrap()
            >= 1
    );
    // The package page pages versions and files on their own routes.
    for (route, field) in [
        ("versions?package=acme-model-kit", "versions"),
        ("files?package=acme-model-kit&version=0.4.2", "files"),
    ] {
        let page = get(
            &app,
            &format!("/api/package-registries/{}/packages/{route}", reg.id),
        )
        .await;
        assert_eq!(
            json_body(page).await[field].as_array().map(Vec::len),
            Some(1)
        );
    }
    let half_cursor = format!(
        "/api/package-registries/{}/packages/versions?package=acme-model-kit&before_ms=1",
        reg.id
    );
    assert_eq!(
        get(&app, &half_cursor).await.status(),
        StatusCode::BAD_REQUEST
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

    let recovery = format!("/api/package-registries/{}/deleted", gen_reg.id);
    let deleted = json_body(get(&app, &recovery).await).await;
    assert_eq!(deleted["items"][0]["package"], "crab-cli");
    assert_eq!(deleted["items"][0]["version"], "1.0.0");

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
    let recovered = json_body(get(&app, &recovery).await).await;
    assert_eq!(recovered["items"], json!([]));

    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn owner_registry_list_pages_through_every_registry() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    for slug in ["alpha", "beta", "gamma"] {
        create_registry(&app, "acme", slug, "generic", RegistryVisibility::Private).await;
    }
    let mut pages = Vec::new();
    let mut after = String::new();
    loop {
        let uri = format!("/api/owners/acme/package-registries?limit=2{after}");
        let page = json_body(get(&app, &uri).await).await;
        pages.push(
            page["registries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|registry| registry["slug"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>(),
        );
        let Some(next) = page["next_slug"].as_str() else {
            break;
        };
        after = format!("&after={next}");
    }
    assert_eq!(pages, [vec!["alpha", "beta"], vec!["gamma"]]);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_only_list_names_registries_without_their_records_or_usage() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    create_registry(
        &app,
        "acme",
        "tools",
        "generic",
        RegistryVisibility::Private,
    )
    .await;
    create_registry(&app, "acme", "web", "npm", RegistryVisibility::Private).await;
    let page =
        json_body(get(&app, "/api/owners/acme/package-registries?routes_only=true").await).await;
    let named = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|route| (route["slug"].clone(), route["ecosystem"].clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        (named, page["registries"].clone(), page["stats"].clone()),
        (
            vec![
                (json!("tools"), json!("generic")),
                (json!("web"), json!("npm"))
            ],
            json!([]),
            json!({})
        )
    );
    close(&server).await;
}

/// Offset clients get an exact total. Cursor clients seek within the same search.
#[tokio::test(flavor = "multi_thread")]
async fn package_list_searches_and_pages_every_package() {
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
    for name in ["alpha", "alphabet", "beta"] {
        let uri = format!("/pkg/acme/files/generic/{name}/1.0.0/{name}.bin");
        assert_eq!(
            send(&app, "PUT", &uri, &tok.secret, "x").await.status(),
            StatusCode::CREATED
        );
    }
    let mut pages = Vec::new();
    for query in ["?q=ALPHA", "?q=&skip=2", "?q=ALPHA&after=alpha"] {
        let uri = format!("/api/package-registries/{}/packages{query}", reg.id);
        let page = json_body(get(&app, &uri).await).await;
        let names: Vec<Value> = page["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["package"].clone())
            .collect();
        pages.push((names, page["total"].clone(), page["more"].clone()));
    }
    assert_eq!(
        pages,
        [
            (
                vec![json!("alpha"), json!("alphabet")],
                json!(2),
                json!(false)
            ),
            (vec![json!("beta")], json!(3), json!(false)),
            (vec![json!("alphabet")], Value::Null, json!(false)),
        ]
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn registry_opens_by_slug_and_unknown_slugs_are_not_found() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(
        &app,
        "acme",
        "tools",
        "generic",
        RegistryVisibility::Private,
    )
    .await;
    let found = json_body(get(&app, "/api/owners/acme/package-registries/tools").await).await;
    let missing = get(&app, "/api/owners/acme/package-registries/absent").await;
    assert_eq!(
        (found["id"].clone(), missing.status()),
        (json!(reg.id), StatusCode::NOT_FOUND)
    );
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
async fn maven_artifact_ids_ending_in_snapshot_keep_artifact_metadata() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "java", "maven", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "deploy", TokenScope::Write).await;
    let base = "/pkg/acme/java/maven/com/acme/hello-SNAPSHOT";
    let put = send(
        &app,
        "PUT",
        &format!("{base}/1.0.0/hello-SNAPSHOT-1.0.0.jar"),
        &tok.secret,
        "jar",
    )
    .await;
    assert_eq!(put.status(), StatusCode::CREATED);

    let metadata = send(
        &app,
        "GET",
        &format!("{base}/maven-metadata.xml"),
        &tok.secret,
        Body::empty(),
    )
    .await;
    let xml = String::from_utf8(bytes_body(metadata).await).unwrap();
    assert!(
        xml.contains("<artifactId>hello-SNAPSHOT</artifactId>")
            && xml.contains("<release>1.0.0</release>"),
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

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn revoked_upload_is_rejected_after_staging_and_cannot_publish() {
    use crate::tests::requests::Requests;
    let mut server = fixture().await;
    let requests = Arc::new(Requests::default());
    let store = crab_storage::Store::new(requests.clone());
    Arc::get_mut(&mut server).unwrap().package_storage = Some(
        crate::packages::PackageStorageRoot::new(store.clone(), "test".into()),
    );
    let app = http::router(server.clone());
    let reg = create_registry(
        &app,
        "acme",
        "files",
        "generic",
        RegistryVisibility::Private,
    )
    .await;
    let writer = create_token(&app, reg.id, "publisher", TokenScope::Write).await;
    let reader = create_token(&app, reg.id, "reader", TokenScope::Read).await;
    let uri = "/pkg/acme/files/generic/tool/1/file";
    requests.refuse(".crab/packages/");
    let failed = send(&app, "PUT", uri, &writer.secret, "partial").await;
    assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
    requests.release();
    requests.take();
    requests.hold(".crab/packages/");
    let publish = send(&app, "PUT", uri, &writer.secret, "bytes");
    let revoke = async {
        let path = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            requests.arrival("PUT", ".crab/packages/"),
        )
        .await
        .unwrap();
        crate::packages::revoke_registry_token(&server, reg.id, writer.summary.token_id, "local")
            .await
            .unwrap();
        requests.release();
        path
    };
    let (reply, path) = tokio::join!(publish, revoke);
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    assert!(matches!(
        store.head(&object_store::path::Path::from(path)).await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    assert_eq!(
        send(&app, "GET", uri, &reader.secret, Body::empty())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn writer_lifetime_and_quota_apply_to_concurrent_publications_but_allow_reuse() {
    let server = fixture().await;
    let app = http::router(server.clone());
    let reg = create_registry(
        &app,
        "acme",
        "files",
        "generic",
        RegistryVisibility::Private,
    )
    .await;
    let old = create_token(&app, reg.id, "publisher", TokenScope::Write).await;
    let root = format!("/api/package-registries/{}", reg.id);
    let policy = json!({"expected_policy_revision":reg.policy_revision, "quota_bytes":4, "short_lived_writers":true});
    assert_eq!(
        manage(&app, "PATCH", &root, Body::from(policy.to_string()))
            .await
            .status(),
        StatusCode::OK
    );
    let first = "/pkg/acme/files/generic/tool/1/file";
    let second = "/pkg/acme/files/generic/tool/2/file";
    assert_eq!(
        send(&app, "PUT", first, &old.secret, "same").await.status(),
        StatusCode::FORBIDDEN
    );
    let tokens = format!("{root}/tokens");
    let mut body = json!({"name":"ci", "scope":"write"});
    assert_eq!(
        manage(&app, "POST", &tokens, Body::from(body.to_string()))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    body["expires_at_ms"] = json!(crate::cells::unix_now_ms().unwrap() + 900_000);
    let issued = manage(&app, "POST", &tokens, Body::from(body.to_string())).await;
    assert_eq!(issued.status(), StatusCode::CREATED);
    let writer: CreatedRegistryToken = serde_json::from_value(json_body(issued).await).unwrap();
    // A PUT without a declared length reserves the maximum upload size
    // and can exhaust admission before both clients reach the quota check.
    let publish = |path: &str, bytes: &'static str| {
        app.clone().oneshot(
            Request::put(path)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, bearer(&writer.secret))
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap(),
        )
    };
    let (a, b) = tokio::join!(publish(first, "left"), publish(second, "next"));
    let (a, b) = (a.unwrap(), b.unwrap());
    let (loser, winner) = match (a.status(), b.status()) {
        (StatusCode::CREATED, StatusCode::FORBIDDEN) => (second, "left"),
        (StatusCode::FORBIDDEN, StatusCode::CREATED) => (first, "next"),
        other => panic!("expected exactly one commit, got {other:?}"),
    };
    assert_eq!(
        send(&app, "GET", loser, &old.secret, Body::empty())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(&app, "PUT", loser, &writer.secret, winner)
            .await
            .status(),
        StatusCode::CREATED
    );
    let download = send(&app, "GET", loser, &old.secret, Body::empty()).await;
    assert_eq!(bytes_body(download).await, winner.as_bytes());
    let metadata = json_body(manage(&app, "GET", &root, Body::empty()).await).await;
    assert_eq!(metadata["stored_bytes"], 4);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pausing_during_staging_blocks_commit_and_retention_until_resume() {
    let mut server = fixture().await;
    let requests = Arc::new(crate::tests::requests::Requests::default());
    let store = crab_storage::Store::new(requests.clone());
    Arc::get_mut(&mut server).unwrap().package_storage = Some(
        crate::packages::PackageStorageRoot::new(store.clone(), "test".into()),
    );
    let app = http::router(server.clone());
    let (reg, secret) = three_generic_versions(&app).await;
    let rules = json!({ "delete_after_days": 0, "keep_latest": 2 });
    assert_eq!(save_retention(&app, &reg, rules).await, StatusCode::OK);
    let revision = reg.policy_revision + 1;
    let root = format!("/api/package-registries/{}", reg.id);
    let uri = "/pkg/acme/files/generic/tool/4/tool.bin";
    let policy = |revision: u64, paused: bool| {
        manage(
            &app,
            "PATCH",
            &root,
            Body::from(
                json!({
                    "expected_policy_revision": revision, "writes_paused": paused,
                })
                .to_string(),
            ),
        )
    };
    requests.take();
    requests.hold(".crab/packages/");
    let pause = async {
        let path = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            requests.arrival("PUT", ".crab/packages/"),
        )
        .await
        .unwrap();
        let response = policy(revision, true).await;
        requests.release();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json_body(response).await["writes_paused"], true);
        path
    };
    let (response, path) = tokio::join!(send(&app, "PUT", uri, &secret, "new"), pause);
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(matches!(
        store.head(&object_store::path::Path::from(path)).await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    assert_eq!(
        send(&app, "GET", uri, &secret, Body::empty())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    crate::packages::retention::sweep(&server).await.unwrap();
    assert_eq!(download_statuses(&app, &secret).await, [StatusCode::OK; 3]);
    assert_eq!(policy(revision, false).await.status(), StatusCode::CONFLICT);
    assert_eq!(
        manage(
            &app,
            "POST",
            &format!("{root}/retention/apply"),
            Body::empty()
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    requests.take();
    assert_eq!(
        send(&app, "PUT", uri, &secret, "new").await.status(),
        StatusCode::FORBIDDEN
    );
    assert!(
        !requests
            .take()
            .iter()
            .any(|(_, path)| path.contains(".crab/packages/"))
    );
    assert_eq!(policy(revision + 1, false).await.status(), StatusCode::OK);
    assert_eq!(
        send(&app, "PUT", uri, &secret, "new").await.status(),
        StatusCode::CREATED
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_a_personal_token_or_browser_session_during_staging_discards_the_upload() {
    use crate::tests::http::{Harness, organizations::bootstrap};
    let requests = Arc::new(crate::tests::requests::Requests::default());
    let store = crab_storage::Store::new(requests.clone());
    let h = Harness::with_ci_key_store("registry-revoke", store.clone()).await;
    let alice = h.login().await;
    h.choose_username(&alice, "alice").await;
    let (org, _, _) = bootstrap(&h).await;
    let owner = format!("eng-{}", org.simple());
    let cookie = h.login().await;
    let registry = h
        .write(
            reqwest::Method::POST,
            &format!("/api/owners/{owner}/package-registries"),
            &cookie,
            json!({"slug":"files","ecosystem":"generic"}),
        )
        .await;
    assert_eq!(registry.status(), StatusCode::CREATED);
    let registry: RegistryRecord = registry.json().await.unwrap();
    let session = h.json("/api/session", &cookie).await;
    let issued: Value = h
        .write(
            reqwest::Method::POST,
            "/api/personal-access-tokens",
            &cookie,
            json!({"name":"publish","scopes":["repo"],"expires_in_days":7,
            "request_id":Uuid::now_v7(),"expected_sign_in_id":session["sign_in_id"]}),
        )
        .await
        .json()
        .await
        .unwrap();
    let pat = &issued["credential"];
    let uri = format!("{}/pkg/{owner}/files/generic/tool/1/file.bin", h.origin);
    for browser in [false, true] {
        requests.take();
        requests.hold(".crab/packages/");
        let publish = if browser {
            h.http.put(format!("{}/api/package-registries/{}/packages/upload?package=tool&version=1&filename=file.bin", h.origin,registry.id))
                .header(header::ORIGIN,&h.origin)
                .header(header::COOKIE,&cookie)
                .header("x-csrf-token",session["csrf"].as_str().unwrap())
        } else {
            h.http.put(&uri).bearer_auth(pat["token"].as_str().unwrap())
        }.body("payload").send();
        let revoke = async {
            let path = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                requests.arrival("PUT", ".crab/packages/"),
            )
            .await
            .unwrap();
            let revoked = if browser {
                h.write(reqwest::Method::POST, "/auth/logout", &cookie, json!({}))
                    .await
            } else {
                let id = pat["id"].as_str().unwrap();
                h.write(
                    reqwest::Method::DELETE,
                    &format!("/api/personal-access-tokens/{id}"),
                    &cookie,
                    json!({}),
                )
                .await
            };
            requests.release();
            assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
            path
        };
        let (response, path) = tokio::join!(publish, revoke);
        assert_eq!(
            response.unwrap().status(),
            StatusCode::FORBIDDEN,
            "browser={browser}"
        );
        assert!(matches!(
            store.head(&object_store::path::Path::from(path)).await,
            Err(crab_storage::StorageError::NotFound { .. })
        ));
    }
    h.close().await;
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

fn npm_publish_body(version: &str) -> String {
    let tgz = [b"\x1f\x8b\x08\x00".as_slice(), version.as_bytes()].concat();
    json!({
        "name": "hello",
        "dist-tags": { "latest": version },
        "versions": { version: { "name": "hello", "version": version } },
        "_attachments": { format!("hello-{version}.tgz"): { "data": STANDARD.encode(tgz) } }
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn npm_unpublish_removes_one_version_then_the_package() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "js", "npm", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "npm-admin", TokenScope::Admin).await;
    for version in ["1.0.0", "1.1.0"] {
        let put = send(
            &app,
            "PUT",
            "/pkg/acme/js/npm/hello",
            &tok.secret,
            npm_publish_body(version),
        )
        .await;
        assert_eq!(put.status(), StatusCode::CREATED);
    }
    let packument = json!({
        "name": "hello",
        "dist-tags": { "latest": "1.0.0" },
        "versions": { "1.0.0": { "name": "hello", "version": "1.0.0" } }
    });
    // `npm unpublish hello@1.1.0` saves the packument without that version, then
    // deletes the tarball at its URL path joined onto the registry URL.
    let mut statuses = vec![
        send(
            &app,
            "PUT",
            "/pkg/acme/js/npm/hello/-rev/undefined",
            &tok.secret,
            packument.to_string(),
        )
        .await
        .status(),
        send(
            &app,
            "DELETE",
            "/pkg/acme/js/npm/pkg/acme/js/npm/hello/-/hello-1.1.0.tgz/-rev/undefined",
            &tok.secret,
            Body::empty(),
        )
        .await
        .status(),
    ];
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
    // `npm unpublish hello --force` removes the rest.
    for method in ["DELETE", "GET"] {
        let uri = match method {
            "DELETE" => "/pkg/acme/js/npm/hello/-rev/undefined",
            _ => "/pkg/acme/js/npm/hello",
        };
        statuses.push(
            send(&app, method, uri, &tok.secret, Body::empty())
                .await
                .status(),
        );
    }

    let versions: Vec<&str> = read["versions"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        (statuses, read["dist-tags"].clone(), versions),
        (
            vec![
                StatusCode::OK,
                StatusCode::OK,
                StatusCode::OK,
                StatusCode::NOT_FOUND
            ],
            json!({ "latest": "1.0.0" }),
            vec!["1.0.0"]
        )
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn npm_unpublish_needs_an_admin_token() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "js", "npm", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "npm-ci", TokenScope::Write).await;
    let put = send(
        &app,
        "PUT",
        "/pkg/acme/js/npm/hello",
        &tok.secret,
        npm_publish_body("1.0.0"),
    )
    .await;
    assert_eq!(put.status(), StatusCode::CREATED);

    let delete = send(
        &app,
        "DELETE",
        "/pkg/acme/js/npm/hello/-rev/undefined",
        &tok.secret,
        Body::empty(),
    )
    .await;
    assert_eq!(delete.status(), StatusCode::FORBIDDEN);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cargo_search_finds_crates_by_name() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "crates", "cargo", RegistryVisibility::Private).await;
    let tok = create_token(&app, reg.id, "cargo-ci", TokenScope::Write).await;
    for name in ["serde-lite", "tokio-lite"] {
        let meta = json!({ "name": name, "vers": "0.1.0", "deps": [], "features": {},
            "description": format!("{name} crate") });
        let put = send(
            &app,
            "PUT",
            "/pkg/acme/crates/cargo/api/v1/crates/new",
            &tok.secret,
            cargo_publish_body(&meta, name.as_bytes()),
        )
        .await;
        assert_eq!(put.status(), StatusCode::OK);
    }

    // Cargo treats `-` and `_` alike in crate names.
    let found = json_body(
        send(
            &app,
            "GET",
            "/pkg/acme/crates/cargo/api/v1/crates?q=Serde_Lite&per_page=10",
            &tok.secret,
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(
        found,
        json!({
            "crates": [{ "name": "serde-lite", "max_version": "0.1.0", "description": "serde-lite crate" }],
            "meta": { "total": 1 }
        })
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn maven_checksum_uploads_must_match_the_stored_file() {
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
    let sha256 =
        crate::packages::storage::hex_lower(&<sha2::Sha256 as sha2::Digest>::digest(b"jar-bytes"));

    let mut statuses = Vec::new();
    for checksum in [sha256.to_uppercase(), "0".repeat(64)] {
        let uri = format!("{jar}.sha256");
        statuses.push(
            send(&app, "PUT", &uri, &tok.secret, checksum)
                .await
                .status(),
        );
    }
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::BAD_REQUEST]);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_and_private_registries_answer_alike() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    create_registry(&app, "acme", "js", "npm", RegistryVisibility::Private).await;
    let other = create_registry(&app, "acme", "other", "npm", RegistryVisibility::Private).await;
    let foreign = create_token(&app, other.id, "npm-ci", TokenScope::Read).await;
    let probe = |registry: &str, credential: Option<&str>| {
        let mut request = Request::builder()
            .uri(format!("/pkg/acme/{registry}/npm/hello"))
            .header("host", "localhost:8788");
        if let Some(secret) = credential {
            request = request.header(header::AUTHORIZATION, bearer(secret));
        }
        app.clone().oneshot(request.body(Body::empty()).unwrap())
    };

    let mut statuses = Vec::new();
    for credential in [None, Some(foreign.secret.as_str())] {
        statuses.push([
            probe("js", credential).await.unwrap().status(),
            probe("missing", credential).await.unwrap().status(),
        ]);
    }
    assert_eq!(statuses, [[StatusCode::UNAUTHORIZED; 2]; 2]);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn non_member_accounts_see_private_registries_as_missing() {
    use crate::tests::http::{Harness, organizations::bootstrap};
    let h = Harness::with_ci_key("packages").await;
    let alice = h.login().await;
    h.choose_username(&alice, "alice").await;
    let (organization, _, _) = bootstrap(&h).await;
    let owner = format!("eng-{}", organization.simple());
    let alice = h.login().await;
    let created = h
        .write(
            reqwest::Method::POST,
            &format!("/api/owners/{owner}/package-registries"),
            &alice,
            json!({"slug": "js", "ecosystem": "npm", "display_name": "JS",
                "description": "", "visibility": RegistryVisibility::Private}),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    h.choose_username(&bob, "bob").await;
    let session = h.json("/api/session", &bob).await;
    let issued: Value = h
        .write(
            reqwest::Method::POST,
            "/api/personal-access-tokens",
            &bob,
            json!({"name": "npm", "scopes": ["repo"], "expires_in_days": 7,
                "request_id": Uuid::now_v7(), "expected_sign_in_id": session["sign_in_id"]}),
        )
        .await
        .json()
        .await
        .unwrap();
    let token = issued["credential"]["token"].as_str().unwrap();
    let probe = |registry: &str| {
        h.http
            .get(format!("{}/pkg/{owner}/{registry}/npm/hello", h.origin))
            .bearer_auth(token)
            .send()
    };

    let statuses = [
        probe("js").await.unwrap().status(),
        probe("missing").await.unwrap().status(),
    ];
    assert_eq!(statuses, [StatusCode::NOT_FOUND; 2]);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn personal_token_publication_tracks_current_team_membership_without_changing_reads() {
    use crate::tests::http::{Harness, organizations::bootstrap};
    use reqwest::Method;

    let h = Harness::with_ci_key("package-teams").await;
    let (org, _, member) = bootstrap(&h).await;
    let owner = format!("eng-{}", org.simple());
    let alice = h.login().await;
    h.choose_username(&alice, "alice").await;
    let alice = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    h.choose_username(&bob, "bob").await;
    let bob = h.login().await;
    let root = format!("/api/organizations/{org}");
    let offer: Value = h
        .write(
            Method::PUT,
            &format!("{root}/invitations/{member}"),
            &alice,
            json!({"version":0,"role":"member"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    h.write(
        Method::POST,
        &format!("{root}/invitation"),
        &bob,
        json!({"version":offer["version"],"accept":true}),
    )
    .await
    .error_for_status()
    .unwrap();
    let team = Uuid::now_v7();
    let commands = format!("{root}/teams/commands");
    h.write(Method::POST, &commands, &alice,
        json!({"request_id":team,"command":{"kind":"create","name":"Release","description":"","visibility":"secret"}}))
        .await.error_for_status().unwrap();
    let reg: RegistryRecord = h
        .write(
            Method::POST,
            &format!("/api/owners/{owner}/package-registries"),
            &alice,
            json!({"slug":"files","ecosystem":"generic"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let path = format!("/api/package-registries/{}", reg.id);
    let teams = format!("{path}/publisher-teams");
    let policy =
        |id| json!({"expected_policy_revision":reg.policy_revision,"publisher_teams":[id]});
    assert_eq!(
        h.write(Method::PATCH, &path, &alice, policy(Uuid::now_v7()))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    h.write(Method::PATCH, &path, &alice, policy(team))
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(h.json(&teams, &alice).await, json!([team]));
    let hidden = h
        .http
        .get(format!("{}{teams}", h.origin))
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap();
    assert!(!hidden.status().is_success());
    let session = h.json("/api/session", &bob).await;
    let issued: Value = h
        .write(
            Method::POST,
            "/api/personal-access-tokens",
            &bob,
            json!({"name":"publisher","scopes":["repo"],"expires_in_days":7,
            "request_id":Uuid::now_v7(),"expected_sign_in_id":session["sign_in_id"]}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let secret = issued["credential"]["token"].as_str().unwrap();
    let file = |n| format!("{}/pkg/{owner}/files/generic/tool/{n}/file", h.origin);
    let publish = |n| h.http.put(file(n)).bearer_auth(secret).body("team").send();
    assert_eq!(publish(1).await.unwrap().status(), StatusCode::FORBIDDEN);
    for (version, role, expected) in [
        (0, Some("member"), StatusCode::CREATED),
        (1, None, StatusCode::FORBIDDEN),
    ] {
        h.write(
            Method::POST,
            &commands,
            &alice,
            json!({"request_id": Uuid::now_v7(),
            "command":{"kind":"member","team":team,"member":member,"version":version,"role":role}}),
        )
        .await
        .error_for_status()
        .unwrap();
        assert_eq!(publish(version + 1).await.unwrap().status(), expected);
    }
    let data = h
        .http
        .get(file(1))
        .bearer_auth(secret)
        .send()
        .await
        .unwrap();
    assert_eq!(data.text().await.unwrap(), "team");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_are_refused_rather_than_queued_when_memory_is_reserved() {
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
    let uri = "/pkg/acme/files/generic/tool/1.0.0/tool.bin";
    // A write whose working memory is the whole budget leaves none for uploads.
    let budget_mib = server.hub_writes.bytes().0 / (1024 * 1024);
    let (held, _) = server
        .hub_writes
        .read_body(
            &server,
            "test",
            &Default::default(),
            Body::empty(),
            budget_mib,
            0,
        )
        .await
        .unwrap();

    let busy = send(&app, "PUT", uri, &tok.secret, "bytes").await;
    let retry_after = busy.headers().get(header::RETRY_AFTER).cloned();
    drop(held);
    let stored = send(&app, "PUT", uri, &tok.secret, "bytes").await.status();
    assert_eq!(
        (busy.status(), retry_after, stored),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some(header::HeaderValue::from_static("1")),
            StatusCode::CREATED
        )
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_declaring_more_than_the_limit_are_refused_unread() {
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

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/pkg/acme/files/generic/tool/1.0.0/tool.bin")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, bearer(&tok.secret))
                .header(header::CONTENT_LENGTH, u64::MAX.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    close(&server).await;
}

async fn manage(app: &Router, method: &str, uri: &str, body: Body) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(body)
                .unwrap(),
        )
        .await
        .unwrap()
}

/// A generic registry holding versions 1.0.0, 2.0.0 and 3.0.0 of `tool`, and
/// a read token for downloading them.
async fn three_generic_versions(app: &Router) -> (RegistryRecord, String) {
    let reg = create_registry(app, "acme", "files", "generic", RegistryVisibility::Private).await;
    let tok = create_token(app, reg.id, "ci", TokenScope::Write).await;
    for version in ["1.0.0", "2.0.0", "3.0.0"] {
        let uri = format!("/pkg/acme/files/generic/tool/{version}/tool.bin");
        assert_eq!(
            send(app, "PUT", &uri, &tok.secret, version).await.status(),
            StatusCode::CREATED
        );
    }
    (reg, tok.secret)
}

#[tokio::test(flavor = "multi_thread")]
async fn package_reads_wait_for_a_burst_but_writes_fail_fast() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (reg, _) = three_generic_versions(&app).await;
    let slots = server.app_admission.available_permits() as u32;
    let held = server.app_admission.acquire_many(slots).await.unwrap();
    let url = format!("/api/package-registries/{}/packages?after=", reg.id);
    let read = manage(&app, "GET", &url, Body::empty());
    tokio::pin!(read);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut read)
            .await
            .is_err()
    );
    let write = manage(
        &app,
        "POST",
        "/api/owners/acme/package-registries",
        Body::from("{}"),
    )
    .await;
    drop(held);
    assert_eq!(
        (write.status(), read.await.status()),
        (StatusCode::TOO_MANY_REQUESTS, StatusCode::OK)
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn package_downloads_release_bulk_capacity_when_the_body_is_dropped() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (_, secret) = three_generic_versions(&app).await;
    let url = "/pkg/acme/files/generic/tool/1.0.0/tool.bin";
    let capacity = server.bulk_reads.available_permits();
    let response = send(&app, "GET", url, &secret, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let held = server.bulk_reads.available_permits();
    drop(response);
    assert_eq!(
        (held, server.bulk_reads.available_permits()),
        (capacity - 1, capacity)
    );
    close(&server).await;
}

async fn save_retention(app: &Router, reg: &RegistryRecord, retention: Value) -> StatusCode {
    manage(
        app,
        "PUT",
        &format!("/api/package-registries/{}/retention", reg.id),
        Body::from(
            json!({
                "expected_policy_revision": reg.policy_revision,
                "retention": retention,
            })
            .to_string(),
        ),
    )
    .await
    .status()
}

async fn download_statuses(app: &Router, secret: &str) -> Vec<StatusCode> {
    let mut statuses = Vec::new();
    for version in ["1.0.0", "2.0.0", "3.0.0"] {
        let uri = format!("/pkg/acme/files/generic/tool/{version}/tool.bin");
        statuses.push(send(app, "GET", &uri, secret, Body::empty()).await.status());
    }
    statuses
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_preview_lists_what_rules_would_remove() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (reg, _) = three_generic_versions(&app).await;

    let preview = json_body(
        manage(
            &app,
            "GET",
            &format!(
                "/api/package-registries/{}/retention/preview?delete_after_days=0&keep_latest=1",
                reg.id
            ),
            Body::empty(),
        )
        .await,
    )
    .await;

    let versions: Vec<&Value> = preview["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| &candidate["version"])
        .collect();
    assert_eq!(versions, [&json!("1.0.0"), &json!("2.0.0")]);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn applying_retention_removes_versions_beyond_the_kept_count() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (reg, secret) = three_generic_versions(&app).await;
    let rules = json!({ "delete_after_days": 0, "keep_latest": 1 });
    assert_eq!(save_retention(&app, &reg, rules).await, StatusCode::OK);

    let applied = manage(
        &app,
        "POST",
        &format!("/api/package-registries/{}/retention/apply", reg.id),
        Body::empty(),
    )
    .await;
    assert_eq!(applied.status(), StatusCode::OK);

    assert_eq!(
        download_statuses(&app, &secret).await,
        [StatusCode::NOT_FOUND, StatusCode::NOT_FOUND, StatusCode::OK]
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_applies_saved_retention_rules() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (reg, secret) = three_generic_versions(&app).await;
    let rules = json!({ "delete_after_days": 0, "keep_latest": 2 });
    assert_eq!(save_retention(&app, &reg, rules).await, StatusCode::OK);

    crate::packages::retention::sweep(&server).await.unwrap();

    assert_eq!(
        download_statuses(&app, &secret).await,
        [StatusCode::NOT_FOUND, StatusCode::OK, StatusCode::OK]
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn saving_retention_rules_requires_the_current_policy_revision() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (reg, _) = three_generic_versions(&app).await;
    let stale = RegistryRecord {
        policy_revision: reg.policy_revision + 1,
        ..reg
    };

    let status = save_retention(
        &app,
        &stale,
        json!({ "delete_after_days": 30, "keep_latest": 5 }),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_rules_are_refused_for_container_registries() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(&app, "acme", "images", "oci", RegistryVisibility::Private).await;

    let status = save_retention(
        &app,
        &reg,
        json!({ "delete_after_days": 30, "keep_latest": 5 }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    close(&server).await;
}

fn nuget_package(id: &str, version: &str) -> Vec<u8> {
    use std::io::Write as _;
    let nuspec = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://schemas.microsoft.com/packaging/2013/05/nuspec.xsd">
  <metadata>
    <id>{id}</id>
    <version>{version}</version>
    <authors>Crab</authors>
    <description>{id} for tests</description>
  </metadata>
</package>"#
    );
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    archive
        .start_file(
            format!("{id}.nuspec"),
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    archive.write_all(nuspec.as_bytes()).unwrap();
    archive.finish().unwrap().into_inner()
}

/// Sends a request the way `dotnet nuget` does: the API key in its own
/// header, source credentials as Basic authorization, and a pushed package
/// as the one part of a multipart form.
async fn nuget_request(
    app: &Router,
    method: &str,
    path: &str,
    api_key: Option<&str>,
    credentials: Option<&str>,
    package: Option<Vec<u8>>,
) -> axum::response::Response {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/pkg/acme/nupkgs/nuget/{path}"))
        .header("host", "localhost:8788");
    if let Some(key) = api_key {
        request = request.header("X-NuGet-ApiKey", key);
    }
    if let Some(secret) = credentials {
        request = request.header(header::AUTHORIZATION, basic(secret));
    }
    let body = match package {
        Some(package) => {
            request = request.header(
                "content-type",
                "multipart/form-data; boundary=\"crab-boundary\"",
            );
            let mut body = b"--crab-boundary\r\nContent-Type: application/octet-stream\r\nContent-Disposition: form-data; name=package; filename=package.nupkg; filename*=utf-8''package.nupkg\r\n\r\n".to_vec();
            body.extend_from_slice(&package);
            body.extend_from_slice(b"\r\n--crab-boundary--\r\n");
            Body::from(body)
        }
        None => Body::empty(),
    };
    app.clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

async fn nuget_registry(app: &Router) -> (RegistryRecord, CreatedRegistryToken) {
    let reg = create_registry(app, "acme", "nupkgs", "nuget", RegistryVisibility::Private).await;
    let token = create_token(app, reg.id, "nuget-ci", TokenScope::Write).await;
    (reg, token)
}

/// The types NuGet.Protocol looks up for publishing, restore, registrations
/// and search: a service index without one hides that resource from dotnet.
#[tokio::test(flavor = "multi_thread")]
async fn nuget_service_index_names_the_types_dotnet_looks_up() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (_, tok) = nuget_registry(&app).await;
    let index = nuget_request(&app, "GET", "v3/index.json", None, Some(&tok.secret), None).await;
    let index = json_body(index).await;
    let types: Vec<&str> = index["resources"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|resource| resource["@type"].as_str())
        .collect();
    let missing: Vec<&str> = [
        "PackagePublish/2.0.0",
        "PackageBaseAddress/3.0.0",
        "RegistrationsBaseUrl/3.6.0",
        "SearchQueryService/3.0.0-beta",
    ]
    .into_iter()
    .filter(|wanted| !types.contains(wanted))
    .collect();
    assert!(missing.is_empty(), "missing {missing:?}");
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nuget_push_serves_restore_registrations_and_search() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (_, tok) = nuget_registry(&app).await;
    let stable = nuget_package("Crab.Lib", "1.0.0");
    for package in [stable.clone(), nuget_package("Crab.Lib", "1.1.0-Beta.1")] {
        let push = nuget_request(
            &app,
            "PUT",
            "api/v2/package",
            Some(&tok.secret),
            None,
            Some(package),
        )
        .await;
        assert_eq!(push.status(), StatusCode::CREATED);
    }

    let read = |path: &'static str| {
        let app = app.clone();
        let secret = tok.secret.clone();
        async move { nuget_request(&app, "GET", path, None, Some(&secret), None).await }
    };
    let index = json_body(read("v3-flatcontainer/crab.lib/index.json").await).await;
    let nupkg =
        bytes_body(read("v3-flatcontainer/crab.lib/1.0.0/crab.lib.1.0.0.nupkg").await).await;
    let registration = json_body(read("registration/crab.lib/index.json").await).await;
    let entries: Vec<Value> = registration["items"][0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|leaf| {
            json!([
                leaf["catalogEntry"]["id"],
                leaf["catalogEntry"]["version"],
                leaf["catalogEntry"]["listed"],
            ])
        })
        .collect();
    let stable_search = json_body(read("search?q=crab").await).await;
    let prerelease_search = json_body(read("search?q=crab&prerelease=true").await).await;
    assert_eq!(
        (
            index,
            nupkg == stable,
            entries,
            stable_search["data"][0]["version"].clone(),
            prerelease_search["data"][0]["version"].clone(),
        ),
        (
            json!({ "versions": ["1.0.0", "1.1.0-beta.1"] }),
            true,
            vec![
                json!(["Crab.Lib", "1.0.0", true]),
                json!(["Crab.Lib", "1.1.0-Beta.1", true]),
            ],
            json!("1.0.0"),
            json!("1.1.0-Beta.1"),
        )
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nuget_unlisting_leaves_search_but_keeps_restore() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (_, tok) = nuget_registry(&app).await;
    let key = Some(tok.secret.as_str());
    let package = Some(nuget_package("Crab.Lib", "1.0.0"));
    nuget_request(&app, "PUT", "api/v2/package", key, None, package).await;
    let unlist = nuget_request(
        &app,
        "DELETE",
        "api/v2/package/Crab.Lib/1.0.0",
        key,
        None,
        None,
    )
    .await;

    let mut observed = vec![unlist.status().as_u16().to_string()];
    for path in [
        "v3-flatcontainer/crab.lib/1.0.0/crab.lib.1.0.0.nupkg",
        "registration/crab.lib/index.json",
        "registration/crab.lib/1.0.0.json",
        "search?q=crab",
    ] {
        let response = nuget_request(&app, "GET", path, None, Some(&tok.secret), None).await;
        let status = response.status();
        let body = bytes_body(response).await;
        observed.push(match path {
            "registration/crab.lib/index.json" => {
                let document: Value = serde_json::from_slice(&body).unwrap();
                document["items"][0]["items"][0]["catalogEntry"]["listed"].to_string()
            }
            "registration/crab.lib/1.0.0.json" => {
                let document: Value = serde_json::from_slice(&body).unwrap();
                document["listed"].to_string()
            }
            "search?q=crab" => {
                let document: Value = serde_json::from_slice(&body).unwrap();
                document["data"].to_string()
            }
            _ => status.as_u16().to_string(),
        });
    }
    let relist = nuget_request(
        &app,
        "POST",
        "api/v2/package/Crab.Lib/1.0.0",
        key,
        None,
        None,
    )
    .await;
    observed.push(relist.status().as_u16().to_string());
    let search = nuget_request(&app, "GET", "search?q=crab", None, Some(&tok.secret), None).await;
    observed.push(json_body(search).await["data"][0]["version"].to_string());
    assert_eq!(
        observed,
        ["204", "200", "false", "false", "[]", "200", "\"1.0.0\""]
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nuget_publishing_follows_the_api_key_not_source_credentials() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (reg, write) = nuget_registry(&app).await;
    let read = create_token(&app, reg.id, "nuget-restore", TokenScope::Read).await;
    let mut statuses = Vec::new();
    for (key, credentials) in [(&read.secret, &write.secret), (&write.secret, &read.secret)] {
        let push = nuget_request(
            &app,
            "PUT",
            "api/v2/package",
            Some(key),
            Some(credentials),
            Some(nuget_package("Crab.Lib", "1.0.0")),
        )
        .await;
        statuses.push(push.status());
    }
    assert_eq!(statuses, [StatusCode::FORBIDDEN, StatusCode::CREATED]);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nuget_versions_differing_only_in_case_or_metadata_collide() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let (_, tok) = nuget_registry(&app).await;
    let mut statuses = Vec::new();
    for version in ["1.0.0-beta", "1.0.0-BETA", "1.0.0-beta+build.7"] {
        let push = nuget_request(
            &app,
            "PUT",
            "api/v2/package",
            Some(&tok.secret),
            None,
            Some(nuget_package("Crab.Lib", version)),
        )
        .await;
        statuses.push(push.status());
    }
    assert_eq!(
        statuses,
        [
            StatusCode::CREATED,
            StatusCode::CONFLICT,
            StatusCode::CONFLICT
        ]
    );
    close(&server).await;
}

/// A gem archive whose `metadata.gz` holds the specification fields that
/// RubyGems publication reads, with a runtime dependency on rake.
fn gem_archive(name: &str, version: &str) -> Vec<u8> {
    use std::io::Write as _;
    let specification = format!(
        "--- !ruby/object:Gem::Specification
name: {name}
version: !ruby/object:Gem::Version
  version: {version}
platform: ruby
date: 2026-12-16 00:00:00.000000000 Z
dependencies:
- !ruby/object:Gem::Dependency
  name: rake
  requirement: !ruby/object:Gem::Requirement
    requirements:
    - - \">=\"
      - !ruby/object:Gem::Version
        version: '12.0'
  type: :runtime
summary: {name} summary
"
    );
    let mut metadata = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    metadata.write_all(specification.as_bytes()).unwrap();
    let metadata = metadata.finish().unwrap();
    let mut header = tar::Header::new_ustar();
    header.set_size(metadata.len() as u64);
    header.set_mode(0o444);
    header.set_path("metadata.gz").unwrap();
    header.set_cksum();
    let mut archive = tar::Builder::new(Vec::new());
    archive.append(&header, metadata.as_slice()).unwrap();
    archive.into_inner().unwrap()
}

/// Sends a request the way `gem` does: the API key is the whole
/// Authorization value.
async fn gem_request(
    app: &Router,
    method: &str,
    path: &str,
    secret: &str,
    content_type: &str,
    body: impl Into<Body>,
) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(format!("/pkg/acme/gems/rubygems/{path}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, secret)
                .header("content-type", content_type)
                .body(body.into())
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn rubygems_push_serves_the_compact_index_and_the_gem() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(
        &app,
        "acme",
        "gems",
        "rubygems",
        RegistryVisibility::Private,
    )
    .await;
    let tok = create_token(&app, reg.id, "gem-ci", TokenScope::Write).await;
    let gem = gem_archive("crab_probe", "1.2.0");
    let push = gem_request(
        &app,
        "POST",
        "api/v1/gems",
        &tok.secret,
        "application/octet-stream",
        gem.clone(),
    )
    .await;
    assert_eq!(push.status(), StatusCode::OK);

    let mut bodies = Vec::new();
    for path in ["versions", "info/crab_probe", "gems/crab_probe-1.2.0.gem"] {
        let response =
            gem_request(&app, "GET", path, &tok.secret, "text/plain", Body::empty()).await;
        bodies.push(bytes_body(response).await);
    }
    let hex = crate::packages::storage::hex_lower;
    let info = format!(
        "---\n1.2.0 rake:>= 12.0|checksum:{}\n",
        hex(&<sha2::Sha256 as sha2::Digest>::digest(&gem))
    );
    let md5 = <md5::Md5 as md5::Digest>::digest(info.as_bytes());
    let versions = format!("---\ncrab_probe 1.2.0 {}\n", hex(&md5));
    assert_eq!(bodies, [versions.into_bytes(), info.into_bytes(), gem]);
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rubygems_yank_withdraws_the_version_from_indexes_and_downloads() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_registry(
        &app,
        "acme",
        "gems",
        "rubygems",
        RegistryVisibility::Private,
    )
    .await;
    let tok = create_token(&app, reg.id, "gem-ci", TokenScope::Write).await;
    let gem = gem_archive("crab_probe", "1.2.0");
    let binary = "application/octet-stream";
    gem_request(&app, "POST", "api/v1/gems", &tok.secret, binary, gem).await;
    let yank = gem_request(
        &app,
        "DELETE",
        "api/v1/gems/yank",
        &tok.secret,
        "application/x-www-form-urlencoded",
        "gem_name=crab_probe&version=1.2.0",
    )
    .await;
    assert_eq!(yank.status(), StatusCode::OK);

    let mut observed = Vec::new();
    for path in [
        "versions",
        "info/crab_probe",
        "gems/crab_probe-1.2.0.gem",
        "quick/Marshal.4.8/crab_probe-1.2.0.gemspec.rz",
    ] {
        let response =
            gem_request(&app, "GET", path, &tok.secret, "text/plain", Body::empty()).await;
        let status = response.status();
        let body = bytes_body(response).await;
        observed.push((
            status,
            if status == StatusCode::OK {
                body
            } else {
                Vec::new()
            },
        ));
    }
    let browser = format!(
        "/api/package-registries/{}/packages/download?package=crab_probe&version=1.2.0&filename=crab_probe-1.2.0.gem",
        reg.id
    );
    assert_eq!(get(&app, &browser).await.status(), StatusCode::NOT_FOUND);
    let empty_index = b"---\n".to_vec();
    assert_eq!(
        observed,
        [
            (StatusCode::OK, empty_index.clone()),
            (StatusCode::OK, empty_index),
            (StatusCode::NOT_FOUND, Vec::new()),
            (StatusCode::NOT_FOUND, Vec::new()),
        ]
    );
    close(&server).await;
}

/// npm 7 and later send each version's README inside its manifest. The full
/// packument serves the newest README once, at its top, and keeps READMEs out
/// of version objects, which every index page carries.
#[tokio::test(flavor = "multi_thread")]
async fn npm_packument_serves_the_newest_readme_once() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let registry = create_registry(&app, "acme", "js", "npm", RegistryVisibility::Public).await;
    let token = create_token(&app, registry.id, "npm-ci", TokenScope::Write).await;
    for version in ["1.0.0", "1.1.0"] {
        let tarball = format!("readme-demo {version} tarball");
        let publish = json!({
            "_id": "readme-demo",
            "name": "readme-demo",
            "dist-tags": { "latest": version },
            "versions": {
                version: {
                    "name": "readme-demo",
                    "version": version,
                    "readme": format!("# readme-demo {version}")
                }
            },
            "_attachments": {
                format!("readme-demo-{version}.tgz"): {
                    "content_type": "application/octet-stream",
                    "data": STANDARD.encode(&tarball),
                    "length": tarball.len()
                }
            }
        });
        let published = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/pkg/acme/js/npm/readme-demo")
                    .header("host", "localhost:8788")
                    .header(header::AUTHORIZATION, bearer(&token.secret))
                    .header("content-type", "application/json")
                    .body(Body::from(publish.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(published.status(), StatusCode::CREATED);
    }
    let packument = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/pkg/acme/js/npm/readme-demo")
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let packument = json_body(packument).await;
    let version_readmes: Vec<Option<Value>> = packument["versions"]
        .as_object()
        .unwrap()
        .values()
        .map(|version| version.get("readme").cloned())
        .collect();
    assert_eq!(
        (packument["readme"].clone(), version_readmes),
        (json!("# readme-demo 1.1.0"), vec![None, None])
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn public_registry_serves_only_its_configured_ecosystem() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    create_registry(&app, "acme", "js", "npm", RegistryVisibility::Public).await;
    for path in [
        "/v2/acme/js/service/tags/list",
        "/pkg/acme/js/generic/tool/1/file",
    ] {
        assert_eq!(
            get(&app, path).await.status(),
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
    }
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn registry_directory_filters_before_paging_and_reads_usage_separately() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    for (slug, ecosystem) in [
        ("app-web", "npm"),
        ("app_api", "npm"),
        ("app_models", "pypi"),
        ("app_web", "npm"),
        ("tools", "npm"),
    ] {
        create_registry(&app, "acme", slug, ecosystem, RegistryVisibility::Private).await;
    }
    let path =
        "/api/owners/acme/package-registries?ecosystem=npm&prefix=app_&limit=1&include_usage=false";
    let first = json_body(get(&app, path).await).await;
    assert_eq!(first["stats"], json!({}));
    assert_eq!(first["next_slug"], "app_api");
    let second = json_body(get(&app, &format!("{path}&after=app_api")).await).await;
    assert_eq!(second["registries"][0]["slug"], "app_web");
    assert!(second["next_slug"].is_null());
    let id = second["items"][0]["registry_id"].as_str().unwrap();
    let usage = json_body(get(&app, &format!("/api/package-registries/{id}/usage")).await).await;
    assert_eq!(usage["package_count"], 0);
    for bad in ["ecosystem=unknown", "prefix=app%25"] {
        let path = format!("/api/owners/acme/package-registries?{bad}");
        assert_eq!(get(&app, &path).await.status(), StatusCode::BAD_REQUEST);
    }
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn token_cursor_reaches_older_credentials_even_after_a_new_issue() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let registry = create_registry(&app, "acme", "js", "npm", RegistryVisibility::Private).await;
    let path = format!("/api/package-registries/{}/tokens", registry.id);
    let mut issued = Vec::new();
    for name in ["deploy", "developer", "preview"] {
        let token = create_token(&app, registry.id, name, TokenScope::Read).await;
        issued.push((token.summary.created_at_ms, token.summary.token_id));
    }
    issued.sort_unstable();
    issued.reverse();
    let first = json_body(get(&app, &format!("{path}?limit=2")).await).await;
    assert_eq!(first["more"], true);
    assert_eq!(first["tokens"].as_array().unwrap().len(), 2);
    let last = &first["tokens"][1];
    assert_eq!(last["token_id"], issued[1].1.to_string());
    create_token(&app, registry.id, "new", TokenScope::Read).await;
    let cursor = format!(
        "before_ms={}&before_id={}",
        last["created_at_ms"],
        last["token_id"].as_str().unwrap()
    );
    let older = json_body(get(&app, &format!("{path}?{cursor}")).await).await;
    assert_eq!(older["tokens"][0]["token_id"], issued[2].1.to_string());
    assert_eq!(older["more"], false);
    assert_eq!(
        get(&app, &format!("{path}?before_ms=1")).await.status(),
        StatusCode::BAD_REQUEST
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_publish_rejects_files_that_need_a_native_client() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    for ecosystem in ["npm", "pypi", "oci", "cargo", "nuget", "rubygems", "maven"] {
        let registry = create_registry(
            &app,
            "acme",
            ecosystem,
            ecosystem,
            RegistryVisibility::Private,
        )
        .await;
        let path = format!(
            "/api/package-registries/{}/packages/upload?package=tool&version=1&filename=file",
            registry.id
        );
        let result = manage(&app, "PUT", &path, Body::from("payload")).await;
        assert_eq!(result.status(), StatusCode::BAD_REQUEST, "{ecosystem}");
    }
    close(&server).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn browser_download_requires_membership_and_streams_only_live_files() {
    use crate::tests::{
        http::{Harness, organizations::bootstrap},
        requests::Requests,
    };

    let requests = Arc::new(Requests::default());
    let h =
        Harness::with_ci_key_store("packages", crab_storage::Store::new(requests.clone())).await;
    let alice = h.login().await;
    h.choose_username(&alice, "alice").await;
    let (organization, _, _) = bootstrap(&h).await;
    let owner = format!("eng-{}", organization.simple());
    let alice = h.login().await;
    let registry: RegistryRecord = h
        .write(
            reqwest::Method::POST,
            &format!("/api/owners/{owner}/package-registries"),
            &alice,
            json!({"slug":"files","ecosystem":"generic"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let base = format!("/api/package-registries/{}/packages", registry.id);
    let coordinate = "package=tool&version=1.0.0%2Btest";
    let session = h.json("/api/session", &alice).await;
    let publish = h
        .http
        .put(format!(
            "{}{base}/upload?{coordinate}&filename=build%20%231.bin",
            h.origin
        ))
        .header(header::COOKIE, &alice)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .body("build bytes")
        .send()
        .await
        .unwrap();
    assert_eq!(publish.status(), StatusCode::CREATED);
    requests.take();
    let detail = h.json(&format!("{base}/detail?{coordinate}"), &alice).await;
    let path = detail["files"]["files"][0]["browser_download_path"]
        .as_str()
        .unwrap();
    let url = format!("{}{path}", h.origin);
    let head = h
        .http
        .head(&url)
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()[header::CONTENT_LENGTH], "11");
    let download = h
        .http
        .get(&url)
        .header(header::COOKIE, &alice)
        .header(header::RANGE, "bytes=6-10")
        .send()
        .await
        .unwrap();
    assert_eq!(download.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        download.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename*=UTF-8''build%20%231.bin"
    );
    assert_eq!(download.bytes().await.unwrap().as_ref(), b"bytes");
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    h.choose_username(&bob, "bob").await;
    let denied = h
        .http
        .get(&url)
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    h.write(
        reqwest::Method::DELETE,
        &format!("{base}/versions?{coordinate}"),
        &alice,
        Value::Null,
    )
    .await
    .error_for_status()
    .unwrap();
    let deleted = h
        .http
        .get(&url)
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NOT_FOUND);
    let payload_requests: Vec<_> = requests
        .take()
        .into_iter()
        .filter(|(_, path)| path.contains(".crab/packages/"))
        .map(|(verb, _)| verb)
        .collect();
    assert_eq!(payload_requests, ["GET"]);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the embedded UI, Playwright Chromium and registry client toolchains"]
async fn embedded_registry_browser_round_trip() {
    use crate::tests::http::{Harness, organizations::bootstrap};

    let h = Harness::new(false).await;
    let alice = h.login().await;
    h.choose_username(&alice, "alice").await;
    let (organization, _, _) = bootstrap(&h).await;
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/ui/tests/qualification/package-registry.mjs");
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(600),
        tokio::process::Command::new("node")
            .arg(script)
            .arg(&h.origin)
            .arg(format!("eng-{}", organization.simple()))
            .kill_on_drop(true)
            .output(),
    )
    .await;
    h.close().await;
    let output = output.unwrap().unwrap();
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "local registry load qualification with a real HTTP listener and isolated Cells"]
async fn registry_concurrent_publishes_and_reads_preserve_bytes_and_request_budgets() {
    use crate::tests::{
        http::{Harness, organizations::bootstrap},
        requests::Requests,
    };
    use futures_util::{StreamExt, stream};
    use std::time::Instant;

    let requests = Arc::new(Requests::default());
    let h = Harness::with_ci_key_store("registry-load", crab_storage::Store::new(requests.clone()))
        .await;
    let alice = h.login().await;
    h.choose_username(&alice, "alice").await;
    let (org, _, _) = bootstrap(&h).await;
    let owner = format!("eng-{}", org.simple());
    let alice = h.login().await;
    let record: RegistryRecord = h
        .write(
            reqwest::Method::POST,
            &format!("/api/owners/{owner}/package-registries"),
            &alice,
            json!({"slug":"files","ecosystem":"generic"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let root = format!("/api/package-registries/{}", record.id);
    let token: CreatedRegistryToken = h
        .write(
            reqwest::Method::POST,
            &format!("{root}/tokens"),
            &alice,
            json!({"name":"Load test","scope":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let file = |i: u8| {
        format!(
            "{}/pkg/{owner}/files/generic/tool-{i:03}/1/file.bin",
            h.origin
        )
    };
    let started = Instant::now();
    stream::iter(0_u8..128)
        .for_each_concurrent(4, |i| {
            let request = h.http.put(file(i)).bearer_auth(&token.secret);
            async move {
                let response = request.body(vec![i; 64 * 1024]).send().await.unwrap();
                assert_eq!(response.status(), StatusCode::CREATED);
                response.bytes().await.unwrap();
            }
        })
        .await;
    eprintln!("128 uploads, concurrency 4: {:?}", started.elapsed());
    requests.take();
    let started = Instant::now();
    let mut latencies = stream::iter(0_usize..512)
        .map(|i| {
            let h = &h;
            let alice = &alice;
            let root = &root;
            let token = &token;
            let file = &file;
            async move {
                let start = Instant::now();
                if i % 4 == 0 {
                    let page = h
                        .json(&format!("{root}/packages?after=tool-099"), alice)
                        .await;
                    assert_eq!(page["packages"].as_array().unwrap().len(), 28);
                    assert_eq!(page["packages"][0]["package"], "tool-100");
                } else {
                    let n = (i % 128) as u8;
                    let response = h
                        .http
                        .get(file(n))
                        .bearer_auth(&token.secret)
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    let bytes = response.bytes().await.unwrap();
                    assert_eq!(bytes.len(), 64 * 1024);
                    assert!(bytes.iter().all(|byte| *byte == n));
                }
                start.elapsed()
            }
        })
        .buffer_unordered(32)
        .collect::<Vec<_>>()
        .await;
    latencies.sort_unstable();
    eprintln!(
        "512 mixed reads, concurrency 32: {:?}, p50 {:?}, p95 {:?}, p99 {:?}",
        started.elapsed(),
        latencies[255],
        latencies[486],
        latencies[506]
    );
    let payload: Vec<_> = requests
        .take()
        .into_iter()
        .filter(|(_, path)| path.contains(".crab/packages/"))
        .map(|(verb, _)| verb)
        .collect();
    assert_eq!(payload, vec!["GET"; 384]);

    // Interrupt a sustained stream of directory reads with less frequent
    // requests to another organization. Never substitute the hot page.
    let (other, _, _) = bootstrap(&h).await;
    let other = format!("eng-{}", other.simple());
    let quiet: RegistryRecord = h
        .write(
            reqwest::Method::POST,
            &format!("/api/owners/{other}/package-registries"),
            &alice,
            json!({"slug":"files","ecosystem":"generic"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let paths = [
        format!("{root}/packages?after=tool-099"),
        format!("/api/package-registries/{}/packages?after=", quiet.id),
    ];
    requests.take();
    let start = Instant::now();
    let mut quiet_times = stream::iter(0..1024)
        .map(|i| {
            let quiet = i % 16 == 15;
            let page = h.json(&paths[usize::from(quiet)], &alice);
            async move {
                let request = Instant::now();
                let page = page.await;
                assert_eq!(
                    page["packages"].as_array().unwrap().len(),
                    if quiet { 0 } else { 28 }
                );
                quiet.then(|| request.elapsed())
            }
        })
        .buffer_unordered(16)
        .filter_map(std::future::ready)
        .collect::<Vec<_>>()
        .await;
    quiet_times.sort_unstable();
    eprintln!(
        "1024 two-tenant directory reads, concurrency 16, 15:1 mix: {:?}, quiet p95 {:?}",
        start.elapsed(),
        quiet_times[60]
    );
    assert!(
        !requests
            .take()
            .iter()
            .any(|(_, path)| path.contains(".crab/packages/"))
    );
    h.close().await;
}
