//! Read-only Lance REST namespace, bound to one repository UUID and Git tree.
use super::*;
use axum::{http::Method, routing::post};
use serde_json::Value;

pub(in crate::api::datasets) fn routes() -> Router<Arc<Server>> {
    Router::new().route(
        "/api/repos/{owner}/{name}/datasets/lance/{repository}/{rev}/v1/{*operation}",
        get(list).merge(post(describe)),
    )
}

fn operation(method: &Method, path: &str) -> bool {
    let Some((kind, rest)) = path.split_once('/') else {
        return false;
    };
    let Some((id, action)) = rest.split_once('/') else {
        return false;
    };
    !id.is_empty()
        && matches!(
            (method, kind, action),
            (&Method::GET, "namespace", "list" | "table/list")
                | (
                    &Method::POST,
                    "table",
                    "describe" | "version/describe" | "version/list" | "query"
                )
        )
}

pub(crate) fn managed_write(method: &Method, tail: &str) -> bool {
    *method == Method::POST
        && matches!(
            tail.split('/').collect::<Vec<_>>().as_slice(),
            ["datasets","lance",repo,"managed","v1","table",table,"create"|"insert"|"update"|"delete"]
                if uuid::Uuid::parse_str(repo).is_ok() && !table.is_empty()
        )
}

pub(crate) fn catalog_read(method: &Method, tail: &str) -> bool {
    let Some(rest) = tail.strip_prefix("datasets/lance/") else {
        return false;
    };
    let Some((_, path)) = rest.split_once("/v1/") else {
        return false;
    };
    operation(method, path)
        || (*method == Method::GET
            && matches!(
                rest.split('/').collect::<Vec<_>>().as_slice(),
                [repo,"managed","v1","table",table,"rows"|"count_rows"] if uuid::Uuid::parse_str(repo).is_ok() && !table.is_empty()
            ))
}

#[derive(Deserialize)]
struct Options {
    delimiter: Option<String>,
    page_token: Option<usize>,
    limit: Option<usize>,
}

type Address = (String, String, uuid::Uuid, String, String);

async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<Address>,
    Query(options): Query<Options>,
) -> Result<Response, Problem> {
    read(
        &server,
        &principal,
        address,
        options,
        Method::GET,
        Value::Null,
    )
    .await
}

async fn describe(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<Address>,
    Query(options): Query<Options>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, Problem> {
    if let Some(table) = address
        .4
        .strip_prefix("table/")
        .and_then(|s| s.strip_suffix("/query"))
    {
        let (config, split) = table.split_once('$').ok_or(app::Error::NotFound)?;
        if !supported(config)
            || !supported(split)
            || config.is_empty()
            || split.is_empty()
            || options.delimiter.as_deref().is_some_and(|d| d != "$")
            || options.page_token.is_some()
            || options.limit.is_some()
        {
            return Err(Problem::Capability);
        }
        let repo = app::repository(&server, &principal, &(address.0, address.1))?;
        if repo.id != address.2 {
            return Err(app::Error::NotFound.into());
        }
        exact_revision(&address.3)?;
        let selector = index::Selector {
            rev: address.3,
            config: config.into(),
            split: split.into(),
        };
        // Query results use repository read rights. Only the metadata path
        // below discloses a storage location and requires account S3 access.
        return search::query_table(server, principal, repo, selector, headers, body).await;
    }
    read(&server, &principal, address, options, Method::POST, body).await
}

async fn read(
    server: &Server,
    principal: &Principal,
    (owner, name, id, rev, path): Address,
    options: Options,
    method: Method,
    body: Value,
) -> Result<Response, Problem> {
    if !operation(&method, &path) {
        return Err(app::Error::NotFound.into());
    }
    let repo = app::repository(server, principal, &(owner, name))?;
    if id != repo.id {
        return Err(app::Error::NotFound.into());
    }
    let revision = exact_revision(&rev)?;
    if options.delimiter.as_deref().is_some_and(|d| d != "$") {
        return Err(Problem::Capability);
    }
    let admission =
        read_admission::acquire_metadata(server).map_err(|_| Problem::Capacity("metadata"))?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let response = tokio::time::timeout(DEADLINE, async {
        if !app::membership(server, principal, &repo).await?.s3_access {
            return Err(app::Error::Forbidden.into());
        }
        let data = open(server, &repo, Some(revision), &cancel).await?;
        let result = resolve(&repo, &data, &path, &options, &body).await;
        data.operation.finish(Ok(())).await?;
        if !app::membership(server, principal, &repo).await?.s3_access {
            return Err(app::Error::Forbidden.into());
        }
        result
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(no_store(Json(response)), admission))
}

pub(super) fn supported(value: &str) -> bool {
    value
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn page<'a>(
    key: &str,
    names: impl Iterator<Item = &'a str>,
    options: &Options,
) -> Result<Value, Problem> {
    let limit = options.limit.unwrap_or(32).min(100);
    let start = options.page_token.unwrap_or(0);
    if limit == 0 {
        return Err(input("Invalid catalog page size"));
    }
    let values: Vec<_> = names.skip(start).take(limit + 1).collect();
    let token = (values.len() > limit).then(|| (start + limit).to_string());
    Ok(json!({(key): &values[..values.len().min(limit)], "page_token":token}))
}

async fn resolve(
    repo: &Repository,
    data: &Dataset,
    path: &str,
    options: &Options,
    body: &Value,
) -> Result<Value, Problem> {
    let entries = || {
        data.manifest.splits().filter(|s| {
            supported(s.config)
                && supported(s.split)
                && s.lance.is_some_and(|t| t.path.split('/').all(supported))
        })
    };
    let mut seen = HashSet::new();
    if path == "namespace/$/list" {
        return page(
            "namespaces",
            entries().map(|s| s.config).filter(|s| seen.insert(*s)),
            options,
        );
    }
    if let Some(namespace) = path
        .strip_prefix("namespace/")
        .and_then(|path| path.strip_suffix("/table/list"))
    {
        if !entries().any(|s| s.config == namespace) {
            return Err(app::Error::NotFound.into());
        }
        return page(
            "tables",
            entries().filter(|s| s.config == namespace).map(|s| s.split),
            options,
        );
    }
    let (id, action) = path
        .strip_prefix("table/")
        .and_then(|s| s.split_once('/'))
        .ok_or(app::Error::NotFound)?;
    let (namespace, name) = id.split_once('$').ok_or(app::Error::NotFound)?;
    if body
        .get("id")
        .is_some_and(|v| v != &json!([namespace, name]))
    {
        return Err(input("Conflicting table identifiers"));
    }
    let table = entries()
        .find(|s| s.config == namespace && s.split == name)
        .and_then(|s| s.lance)
        .ok_or(app::Error::NotFound)?;
    let version = table
        .table_version
        .parse::<u64>()
        .map_err(|_| Error::Invalid)?;
    if body
        .get("version")
        .is_some_and(|v| !v.is_null() && v.as_u64() != Some(version))
        || options.page_token.is_some()
    {
        return Err(app::Error::NotFound.into());
    }
    let location = format!(
        "{}/{}/{}",
        repo.config.name,
        data.snapshot.commit_oid(),
        table.path
    );
    if action == "describe" {
        // Unmodified clients must resolve versions through the catalog, even if
        // the committed directory also contains more recent manifests.
        return Ok(
            json!({"namespace":[namespace],"table":name,"version":version,
            "managed_versioning":true,"location":format!("s3://{}/{location}",repo.config.owner)}),
        );
    }
    for file in [
        format!("{:020}.manifest", u64::MAX - version),
        format!("{version}.manifest"),
    ] {
        let relative = format!("_versions/{file}");
        let path = format!("{}/{relative}", table.path);
        let source = match sharded::Source::open(data, &path).await {
            Err(problem) if missing_manifest(&problem) => continue,
            result => result?,
        };
        let item = json!({"version":version,"manifest_path":format!("{location}/{relative}"),"manifest_size":source.size});
        return Ok(if action == "version/list" {
            json!({"versions":[item]})
        } else {
            json!({"version":item})
        });
    }
    Err(app::Error::NotFound.into())
}
