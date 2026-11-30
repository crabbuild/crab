use super::*;
use axum::extract::Path;
use crab_lfs::{LfsLockManager, LockAuthority, lock::preparation as native};
use serde::Deserialize;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Namespace {
    Lfs,
    Native,
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/identities/repositories/{repository}/locks/{namespace}",
            get(status).post(inspect).put(retire),
        )
        .route(
            "/internal/identities/repositories/{repository}/locks/{namespace}/certificate",
            post(certify),
        )
}

async fn manager(server: &Server, id: Uuid, namespace: Namespace) -> app::Result<LfsLockManager> {
    let record = repository(server, id).await?;
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let root = catalog.root();
    let prefix = root.repository_prefix(&record.prefix)?;
    Ok(match namespace {
        Namespace::Lfs => LfsLockManager::lfs(root.store.clone(), &prefix),
        Namespace::Native => LfsLockManager::native(root.store.clone(), &prefix),
    })
}

async fn status(
    State(server): State<Arc<Server>>,
    Path((id, namespace)): Path<(Uuid, Namespace)>,
) -> app::Result<Json<Option<native::Certificate>>> {
    Ok(Json(
        manager(&server, id, namespace)
            .await?
            .preparation_status()
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    after: Option<String>,
}

async fn inspect(
    State(server): State<Arc<Server>>,
    Path((id, namespace)): Path<(Uuid, Namespace)>,
    Json(query): Json<Query>,
) -> app::Result<Json<native::Frame>> {
    let _permit = super::super::admit(&server)?;
    Ok(Json(
        manager(&server, id, namespace)
            .await?
            .inspect_preparation(query.after.as_deref())
            .await?,
    ))
}

async fn validate_operator(server: &Server, operator_input: &native::Operator) -> app::Result<()> {
    let LockAuthority::Account { account } = operator_input.authority else {
        return Err(Error::Invalid(
            "Hosted preparation requires a registered operator account",
        ));
    };
    operator(server, account).await
}

async fn mutate<T, F, Fut>(server: &Server, manager: &LfsLockManager, action: F) -> app::Result<T>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = app::Result<T>>,
{
    let layout = crab_storage::StoreLayout::new(manager.store().clone(), manager.prefix().into());
    // Preparation and publication share this lease. Drain the bounded storage
    // action before release even when cancellation arrives during a CAS.
    crab_remote::publication::with_internal_lease(
        manager.store(),
        &layout,
        crab_coordination::LFS_LOCKS_RESOURCE,
        std::time::Duration::from_secs(30),
        &server.cancellation,
        |cancel| async move {
            let result = if cancel.is_cancelled() {
                Err(Error::CellUnavailable)
            } else {
                action().await
            };
            Ok(result)
        },
    )
    .await
    .map_err(Error::LockPreparationLease)?
}

async fn retire(
    State(server): State<Arc<Server>>,
    Path((id, namespace)): Path<(Uuid, Namespace)>,
    Json(input): Json<native::Retire>,
) -> app::Result<Json<native::Retirement>> {
    let _permit = super::super::admit(&server)?;
    let _guard = server.preparation.resource_maintenance(&server).await?;
    validate_operator(&server, &input.operator).await?;
    let manager = manager(&server, id, namespace).await?;
    Ok(Json(
        mutate(&server, &manager, || async {
            Ok(manager.retire_preparation(input).await?)
        })
        .await?,
    ))
}

async fn certify(
    State(server): State<Arc<Server>>,
    Path((id, namespace)): Path<(Uuid, Namespace)>,
    Json(input): Json<native::Certify>,
) -> app::Result<Json<native::Certificate>> {
    let _permit = super::super::admit(&server)?;
    let _guard = server.preparation.resource_maintenance(&server).await?;
    validate_operator(&server, &input.operator).await?;
    let manager = manager(&server, id, namespace).await?;
    Ok(Json(
        mutate(&server, &manager, || async {
            Ok(manager.certify_preparation(input).await?)
        })
        .await?,
    ))
}
