//! Replica-local serving with one authoritative release and no local ref reads.
use super::*;
use crate::cells::repository::lance_releases::{Manifest, Resolve};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Live {
    expected_release: Option<Uuid>,
    config: Option<String>,
    split: Option<String>,
    query: QueryInput,
    k: usize,
    #[serde(default)]
    conditions: Vec<rows::Predicate>,
    columns: Option<Vec<String>>,
    nprobes: Option<usize>,
}

pub(super) async fn serve(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Json(live): Json<Live>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let admission =
        read_admission::acquire_metadata(&server).map_err(|_| Problem::Capacity("metadata"))?;
    let result = tokio::time::timeout(DEADLINE, async {
        let _permit = server
            .dataset_requests
            .try_acquire()
            .map_err(|_| Problem::Capacity("request"))?;
        let timing = ReadTiming::default();
        let page = rows::PageAdmission::new(&timing);
        page.acquire(&server).await?;
        app::membership(&server, &principal, &repo).await?;
        lance::current_placement(&server, &repo).await?;
        let cell = app::repository_cell(&server, &repo)?;
        let viewer = principal.identity().map_or([0; 32], |user| {
            crate::cells::repository::lance_releases::cohort(repo.id, &user.issuer, &user.subject)
        });
        let table = match (live.config, live.split) {
            (None, None) => None,
            (Some(config), Some(split)) => Some((config, split)),
            _ => return Err(input("Supply config and split together")),
        };
        let (id, generation, manifest, item) = cell
            .client
            .query::<Resolve>(
                cell.target,
                None,
                (index::scope(&repo), viewer, live.expected_release, table),
            )
            .await
            .map_err(app::Error::Cell)?
            .output
            .ok_or(Problem::LanceConflict)?;
        let data = &manifest.data;
        let request = Request {
            release: Some(id),
            text: None,
            rev: data.commit.clone(),
            config: data.config.clone(),
            split: data.split.clone(),
            spec: data.spec.clone(),
            query: live.query,
            k: live.k,
            conditions: live.conditions,
            columns: live.columns,
            unique_key: None,
            nprobes: live.nprobes,
        };
        validate(&request)?;
        if !approved_query(&request, &manifest) {
            return Err(Problem::LanceConflict);
        }
        let decoder = Decoder {
            server: &server,
            repo: &repo,
        };
        let body = search(&decoder, item, request, Some(generation)).await?;
        // Buffer every result until the owner has rechecked the approval and
        // activation ID. A rollback to the same bytes still gets a fresh ID.
        app::membership(&server, &principal, &repo).await?;
        lance::resolve_release(&server, &repo, &principal, Some(id))
            .await?
            .ok_or(Problem::LanceConflict)?;
        Ok(body)
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    let mut response = no_store(([(header::CONTENT_TYPE, "application/json")], result));
    if let Some(fleet) = &server.iceberg.fleet {
        // A canary must detect two origins that terminate on the same worker.
        // Scope the incarnation to this repository and omit internal addresses.
        let mut hash = blake3::Hasher::new_derive_key("Crab Lance serving replica v1");
        hash.update(repo.id.as_bytes());
        hash.update(fleet.node.generation.as_bytes());
        let replica = hash.finalize().to_hex();
        let value = replica[..32].parse().map_err(|_| Error::Invalid)?;
        response.headers_mut().insert("crab-dataset-replica", value);
    }
    Ok(read_admission::retain(response, admission))
}

pub(in crate::api::datasets) async fn verify(
    server: &Server,
    repo: &Repository,
    manifest: &Manifest,
    root: &Artifact,
) -> Result<(), Problem> {
    let _permit = server
        .dataset_requests
        .try_acquire()
        .map_err(|_| Problem::Capacity("request"))?;
    let cache = &server.dataset_indexes.sharded;
    let bytes = cache.read_origin(repo, root, MAX_DIRECTORY).await?;
    let spec = manifest.search.clone();
    let rows = manifest.rows;
    let directory =
        tokio::task::spawn_blocking(move || directory::Root::decode(&bytes, &spec, rows))
            .await
            .map_err(Error::from)??;
    directory.verify(&Decoder { server, repo }).await
}
