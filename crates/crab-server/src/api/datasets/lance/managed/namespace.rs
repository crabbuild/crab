//! Private Namespace operations. Git revision catalogs remain read-only.
use super::*;
use crate::cells::repository::lance::namespace::{
    Commit, Intent, Load, MAX_FILE, Open, Receipt, Snapshot, Subject, Write,
};
use axum::http::{HeaderMap, Method};
use base64::{Engine as _, engine::general_purpose::STANDARD};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().route(
        "/api/repos/{owner}/{name}/datasets/lance/{repository}/managed/v1/table/{table}/{operation}",
        get(handle).post(handle).layer(DefaultBodyLimit::max(MAX_FILE)),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    delimiter: Option<String>,
    mode: Option<String>,
    version: Option<u64>,
    with_table_uri: Option<bool>,
    check_declared: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Describe {
    id: Option<[String; 2]>,
    version: Option<u64>,
    with_table_uri: Option<bool>,
    check_declared: Option<bool>,
}

fn header_value<'a>(headers: &'a HeaderMap, key: &'static str) -> Result<&'a str, Problem> {
    let mut values = headers.get_all(key).iter();
    let value = values
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| input("Supply a request UUID and expected version"))?;
    if values.next().is_some() {
        return Err(input("Duplicate managed write header"));
    }
    Ok(value)
}

async fn subject(access: &Access, writing: bool) -> Result<Subject, Problem> {
    let member = app::membership(&access.server, &access.principal, &access.repo).await?;
    current_placement(&access.server, &access.repo).await?;
    let principal = member.principal;
    let id = access.repo.id;
    if !principal.can_read(id) || (writing && !principal.can_write(id)) {
        return Err(app::Error::Forbidden.into());
    }
    let actor = app::actor(&principal)?;
    Ok(Subject {
        scope: index::scope(&access.repo),
        admin: principal.can_admin(id),
        identity: IdentityKey {
            issuer: actor.issuer,
            subject: actor.subject,
        },
    })
}

type Address = (String, String, Uuid, String, String);

async fn handle(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, repository, table, op)): Path<Address>,
    Query(options): Query<Options>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Problem> {
    let access = Access::new(server, principal, (owner, name, repository))?;
    if access.repo.id != repository {
        return Err(app::Error::NotFound.into());
    }
    let (config, split) = table.split_once('$').ok_or(Problem::Capability)?;
    if ![config, split]
        .iter()
        .all(|s| (1..=128).contains(&s.len()) && catalog::supported(s))
        || options.delimiter.as_deref().is_some_and(|d| d != "$")
        || options.mode.as_deref().is_some_and(|mode| {
            !matches!(
                (op.as_str(), mode),
                ("insert", "append") | ("create", "create")
            )
        })
        || options.with_table_uri == Some(true)
        || options.check_declared == Some(true)
    {
        return Err(Problem::Capability);
    }
    let name = [config.to_owned(), split.to_owned()];
    let mut version = options.version;
    let right = match (method, op.as_str()) {
        (Method::POST, "create" | "insert") => Right::Insert,
        (Method::POST, "update") => Right::Update,
        (Method::POST, "delete") => Right::Delete,
        (Method::POST, "describe") => {
            let data: Describe = serde_json::from_slice(&body).map_err(|_| Problem::Capability)?;
            if data.id.is_some_and(|id| id != name)
                || data.with_table_uri == Some(true)
                || data.check_declared == Some(true)
                || version.zip(data.version).is_some_and(|(a, b)| a != b)
            {
                return Err(Problem::Capability);
            }
            version = version.or(data.version);
            Right::Select
        }
        (Method::GET, "rows" | "count_rows") if body.is_empty() => Right::Select,
        _ => return Err(Problem::Capability),
    };
    let intent = if right == Right::Select {
        None
    } else {
        let request = Uuid::parse_str(header_value(&headers, "x-crab-request-id")?)
            .map_err(|_| input("Invalid request UUID"))?;
        let expected = header_value(&headers, "x-crab-expected-version")?
            .parse::<u64>()
            .map_err(|_| input("Invalid expected version"))?;
        if version.is_some() || request.is_nil() || (expected == 0) != (op == "create") {
            return Err(Problem::LanceConflict);
        }
        Some(Intent {
            request,
            expected,
            right,
            digest: *blake3::hash(&body).as_bytes(),
        })
    };
    let _slot = access
        .server
        .dataset_requests
        .try_acquire()
        .map_err(|_| Problem::Capacity("request"))?;
    tokio::time::timeout(DEADLINE, async {
        let open = Open {
            subject: subject(&access, intent.is_some()).await?,
            name,
            version,
            intent,
        };
        execute(&access, open, &op, body).await
    })
    .await
    .map_err(|_| Problem::Timeout)?
}

fn receipt(request: Uuid, saved: Receipt) -> Response {
    no_store(Json(
        json!({"transaction_id":request,"version":saved.version,"updated_rows":saved.affected,
        "properties":{"crab.table":saved.table.to_string(),"crab.segments":saved.segments.len().to_string()}}),
    ))
}

async fn execute(
    access: &Access,
    mut open: Open,
    op: &str,
    body: Bytes,
) -> Result<Response, Problem> {
    let server = &access.server;
    let repo = &access.repo;
    let cell = app::repository_cell(server, repo)?;
    let loaded = cell
        .client
        .query::<Load>(&cell.target, None, open.clone())
        .await
        .map_err(app::Error::Cell)?
        .output;
    let mut delta = false;
    let prior = match loaded {
        Snapshot::Conflict => return Err(Problem::LanceConflict),
        Snapshot::Missing => return Err(app::Error::NotFound.into()),
        Snapshot::Forbidden => return Err(app::Error::Forbidden.into()),
        Snapshot::Applied(saved) => {
            return Ok(receipt(open.intent.ok_or(Error::Invalid)?.request, saved));
        }
        Snapshot::Vacant => None,
        Snapshot::Current(saved, files) => {
            delta = open.intent.as_ref().is_some_and(|i| saved.delta(i.right));
            let mut batches = Vec::new();
            if !matches!(op, "describe" | "count_rows") {
                for (segment, file) in saved.segments.iter().zip(files) {
                    let file = STANDARD.decode(file).map_err(|_| Error::Invalid)?;
                    let ipc = if segment.rows == 0 {
                        file
                    } else {
                        let (rows, ipc) =
                            worker::partition(server, repo, Scan::Unseal(&file)).await?;
                        if rows != segment.rows as u64 {
                            return Err(Error::Invalid.into());
                        }
                        ipc
                    };
                    batches.push(ipc);
                }
            }
            let ipc = if batches.len() > 1 {
                tokio::task::spawn_blocking(move || mutation::combine(batches))
                    .await
                    .map_err(Error::from)??
            } else {
                batches.pop().unwrap_or_default()
            };
            if open.intent.is_none() {
                let current = subject(access, false).await?;
                if !current.admin
                    && !access
                        .policy(saved.table)
                        .await?
                        .allows(&current.identity, Right::Select)
                {
                    return Err(app::Error::Forbidden.into());
                }
                return Ok(match op {
                    "describe" => no_store(Json(
                        json!({"namespace":[open.name[0]],"table":open.name[1],
                        "version":saved.version,"properties":{"crab.table":saved.table.to_string(),"crab.segments":saved.segments.len().to_string()}}),
                    )),
                    "count_rows" => no_store(Json(saved.rows)),
                    _ => no_store((
                        [(header::CONTENT_TYPE, "application/vnd.apache.arrow.stream")],
                        ipc,
                    )),
                });
            }
            Some(ipc)
        }
    };
    let intent = open.intent.as_ref().ok_or(Error::Invalid)?;
    let (request, right) = (intent.request, intent.right);
    let body = if right == Right::Insert {
        Bytes::from(
            worker::partition(server, repo, Scan::Normalize(&body))
                .await?
                .1,
        )
    } else {
        body
    };
    let name = open.name.clone();
    let (ipc, rows, affected) =
        tokio::task::spawn_blocking(move || mutation::apply(delta, prior, name, right, body))
            .await
            .map_err(Error::from)??;
    let file = if rows == 0 {
        ipc
    } else {
        let (count, file) = worker::partition(server, repo, Scan::Seal(&ipc)).await?;
        if count != rows as u64 {
            return Err(Error::Invalid.into());
        }
        file
    };
    if file.len() > MAX_FILE {
        return Err(Problem::Budget);
    }
    let current = subject(access, true).await?;
    if current.identity != open.subject.identity {
        return Err(app::Error::Forbidden.into());
    }
    open.subject = current;
    let write = Write {
        open,
        rows,
        affected,
        file: STANDARD.encode(file),
    };
    match cell
        .client
        .command::<Commit>(cell.target, app::mutation_identity()?, write)
        .await
        .map_err(app::Error::Cell)?
        .output
    {
        Snapshot::Applied(saved) => {
            tracing::info!(repository=%repo.id,table=%saved.table,version=saved.version,%request,op,"committed managed Lance version");
            Ok(receipt(request, saved))
        }
        Snapshot::Forbidden => Err(app::Error::Forbidden.into()),
        _ => Err(Problem::LanceConflict),
    }
}
